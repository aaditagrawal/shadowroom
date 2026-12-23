#!/usr/bin/env python3
"""Plan native checks and promote only verified artifacts of the exact commit."""

import argparse
import hashlib
import importlib.util
import json
import os
import re
import subprocess
import tomllib
from pathlib import Path

SPEC = importlib.util.spec_from_file_location(
    "copr_publish", Path(__file__).with_name("copr-publish.py")
)
publisher = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(publisher)

BUILDERS = {
    "el8": "packaging/linux/Containerfile",
    "fedora44": "packaging/rpm/Containerfile",
}


def dependency_key(root):
    """Hash the Cargo inputs that release dependencies are compiled from.

    Leaves out the checked application version, features that enable nothing
    else and the profiles for development and tests: none of them reaches a
    dependency in a release build.
    """
    manifest = tomllib.loads((root / "Cargo.toml").read_text())
    lock = tomllib.loads((root / "Cargo.lock").read_text())
    app = manifest["package"]
    (locked,) = [p for p in lock["package"] if p["name"] == app["name"]]
    if locked.pop("version") != app.pop("version"):
        raise ValueError("Cargo.lock does not match the application version")
    features = manifest.get("features", {})
    manifest["features"] = {name: uses for name, uses in features.items() if uses}
    profiles = manifest.get("profile", {})
    manifest["profile"] = {
        name: profile for name, profile in profiles.items() if name == "release"
    }
    return hashlib.sha256(
        json.dumps([manifest, lock], sort_keys=True).encode()
    ).hexdigest()


def codecs_key(root):
    """Fingerprint what the bundled codecs are built from, and nothing else."""
    inputs = json.loads((root / "packaging/release-inputs.json").read_text())["inputs"]
    digest = hashlib.sha256(
        json.dumps([i for i in inputs if i["kind"] == "codecs"], sort_keys=True).encode()
    )
    for name in (BUILDERS["el8"], "scripts/build-release-codecs.sh"):
        digest.update(hashlib.sha256((root / name).read_bytes()).digest())
    return digest.hexdigest()


def fedora_spec_inputs(spec):
    """Omit only literal runtime dependencies at the end of the RPM preamble."""
    header, marker, body = spec.partition(b"\n%description\n")
    if not marker or b"\\\n" in header:
        return spec
    # Even RPM comments can expand macros. Keep the whole spec for unfamiliar
    # syntax, including anything except the conventional architecture suffix.
    runtime = re.compile(
        rb"#[^%\\]*|(?:Requires|Recommends):[ \t]+(?:/usr/bin/[a-zA-Z0-9+_-]+|"
        rb"[a-zA-Z0-9+_.-]+(?:%\{\?_isa\})?"
        rb"(?:[ \t]+(?:>=?|<=?|=)[ \t]+[a-zA-Z0-9+_.:~-]+)?)[ \t]*"
    )
    lines = header.splitlines(keepends=True)
    while lines and (
        not lines[-1].strip() or runtime.fullmatch(lines[-1].rstrip(b"\n"))
    ):
        lines.pop()
    if not lines or not lines[-1].startswith(b"BuildRequires:"):
        return spec
    return b"".join(lines) + marker + body


def fedora_compile_key(root):
    """Fingerprint Fedora's offline build recipe and every vendored patch file."""
    spec = "packaging/rpm/shadowroom.spec.in"
    build = "scripts/ci-fedora-build.sh"
    paths = {
        root / name
        for name in (
            spec,
            build,
            BUILDERS["fedora44"],
            "packaging/linux/release.toml",
            "scripts/rpm-build-srpm.sh",
            "scripts/lib.ts",
            "scripts/rpm-prepare.ts",
            "vendor/xattr/Cargo.toml",
        )
    }
    for folder in ("packaging/rpm", "vendor"):
        paths.update((root / folder).rglob("*"))
    digest = hashlib.sha256()
    for path in sorted(paths):
        if path.is_symlink():
            raise ValueError(f"Unexpected symlink in Fedora build inputs: {path}")
        if path.is_dir():
            continue
        name = path.relative_to(root).as_posix()
        data = path.read_bytes()
        if name == spec:
            data = fedora_spec_inputs(data)
        elif name == build:
            # Ignore only the single-quoted command in the separate clean
            # runtime container. Hash the entire offline rebuild and mounts.
            data = re.sub(
                rb'(?m)(^"\$engine" run --rm --security-opt label=disable -v '
                rb'"\$work/rpm/RPMS/x86_64:/artifacts:ro" \\\n'
                rb"""    "\$runtime_image" bash -euo pipefail -c '\n)[^']*(^    '$)""",
                rb"\1\2",
                data,
            )
        digest.update(name.encode() + b"\0" + hashlib.sha256(data).digest())
    return digest.hexdigest()


def builder_artifact(name, api=publisher.github):
    """Only accept a builder produced by our successful main push workflow."""
    results = api(f"actions/artifacts?name={name}&per_page=30")
    for artifact in results["artifacts"]:
        source = artifact.get("workflow_run") or {}
        if (
            artifact.get("name") != name
            or artifact.get("expired") is not False
            or artifact.get("size_in_bytes", 0) <= 0
            or not re.fullmatch(r"sha256:[0-9a-f]{64}", artifact.get("digest") or "")
            or not re.fullmatch(r"[0-9a-f]{40}", source.get("head_sha") or "")
            or not all(
                type(value) is int and value > 0
                for value in (
                    artifact.get("id"),
                    source.get("id"),
                    source.get("repository_id"),
                )
            )
            or source.get("head_branch") != "main"
            or source.get("head_repository_id") != source.get("repository_id")
        ):
            continue
        run_id = source["id"]
        run = api(f"actions/runs/{run_id}")
        if run.get("id") != run_id:
            continue
        try:
            jobs = api(f"actions/runs/{run_id}/jobs?per_page=100")["jobs"]
            publisher.validate_build_run(run, jobs, source["head_sha"])
        except ValueError:
            continue
        return {"run_id": str(run_id), "artifact_id": str(artifact["id"])}
    return {}


def builder_plan(flavor):
    recipe = BUILDERS[flavor]
    digest = hashlib.sha256(Path(recipe).read_bytes()).hexdigest()
    # Builder names must stay outside publish's shadowroom-* artifact pattern.
    name = f"linux-builder-v1-{flavor}-{digest}"
    data = {"name": name, "recipe": recipe, "image": f"shadowroom-release-{flavor}:ci"}
    if os.environ.get("GITHUB_REPOSITORY") == publisher.REPOSITORY:
        try:
            data.update(builder_artifact(name))
        except (ValueError, subprocess.TimeoutExpired):
            print(
                "::warning::Builder lookup unavailable. Building from the pinned base."
            )
    return data


def needs_native(paths):
    # An allowlist of documentation-only edits; unknown/new files build normally.
    return any(
        name
        and not (
            # The desktop guide embeds its Markdown at compile time.
            (name.startswith("docs/") and not name.startswith("docs/guide/"))
            or name
            in {
                "README.md",
                "CONTRIBUTING.md",
                "LICENSE",
                "THIRD_PARTY_NOTICES.md",
                ".gitignore",
            }
        )
        for name in paths
    )


def reusable_run(sha, api=publisher.github):
    runs = api(
        f"actions/workflows/ci.yml/runs?head_sha={sha}&branch=main&event=push&status=success&per_page=100"
    )["workflow_runs"]
    for run in runs:
        try:
            jobs = api(f"actions/runs/{run['id']}/jobs?per_page=100")["jobs"]
            publisher.validate_build_run(run, jobs, sha)
            artifacts = api(f"actions/runs/{run['id']}/artifacts?per_page=100")[
                "artifacts"
            ]
            publisher.validate_artifacts(artifacts)
        except ValueError:
            continue  # Expired/incomplete builds fall back to fresh native checks.
        return run["id"]
    return ""


def plan(sha):
    reuse = ""
    native = True
    if (
        os.environ.get("GITHUB_EVENT_NAME") == "pull_request"
        and os.environ.get("IS_DRAFT") == "true"
    ):
        native = False
    elif (
        os.environ.get("GITHUB_REF_TYPE") == "tag"
        and os.environ.get("GITHUB_EVENT_NAME") == "push"
    ):
        reuse = reusable_run(sha)
    elif os.environ.get("GITHUB_REF_TYPE") != "tag" and (
        base := os.environ.get("BASE_SHA")
    ):
        changed = subprocess.run(
            ["git", "diff", "--name-only", "-z", base, "HEAD"],
            capture_output=True,
            check=False,
        )
        if changed.returncode == 0:
            native = needs_native(changed.stdout.decode().strip("\0").split("\0"))
    return {"reuse_run_id": str(reuse), "native": str(native).lower()}


def receipt(sha, tag, build_id, run_id, api=publisher.github):
    run = api(f"actions/runs/{build_id}")
    jobs = api(f"actions/runs/{build_id}/jobs?per_page=100")["jobs"]
    if build_id != run_id:
        publisher.validate_build_run(run, jobs, sha)
    else:
        # The publishing job is still running; all native predecessors must pass.
        publisher.require(
            run.get("head_sha") == sha
            and run.get("head_branch") == tag
            and run.get("event") == "push"
            and run.get("path", "").split("@", 1)[0] == ".github/workflows/ci.yml"
            and run.get("head_repository", {}).get("full_name") == publisher.REPOSITORY,
            "Fresh native build differs from the release tag",
        )
        succeeded = {j["name"] for j in jobs if j.get("conclusion") == "success"}
        publisher.require(
            publisher.NATIVE_JOBS <= succeeded, "Native build checks are incomplete"
        )
    artifacts = publisher.validate_artifacts(
        api(f"actions/runs/{build_id}/artifacts?per_page=100")["artifacts"]
    )
    return {
        "schema": 1,
        "tag": tag,
        "source_commit": sha,
        "build_run_id": build_id,
        "publish_run_id": run_id,
        "artifacts": [
            {
                key: a[key]
                for key in ("id", "name", "digest", "size_in_bytes", "expired")
            }
            for a in artifacts
        ],
    }


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--receipt", type=Path)
    parser.add_argument("--builder", choices=BUILDERS)
    args = parser.parse_args()
    if args.receipt:
        run_id = int(os.environ["GITHUB_RUN_ID"])
        build_id = int(os.environ.get("BUILD_RUN_ID") or run_id)
        data = receipt(
            os.environ["GITHUB_SHA"], os.environ["GITHUB_REF_NAME"], build_id, run_id
        )
        args.receipt.parent.mkdir(parents=True, exist_ok=True)
        args.receipt.write_text(json.dumps(data, indent=2) + "\n")
    else:
        if args.builder:
            data = builder_plan(args.builder)
        else:
            data = plan(os.environ["GITHUB_SHA"])
            data["dependency_key"] = dependency_key(Path.cwd())
            data["codecs_key"] = codecs_key(Path.cwd())
            data["fedora_compile_key"] = fedora_compile_key(Path.cwd())
        with Path(os.environ["GITHUB_OUTPUT"]).open("a") as output:
            output.writelines(f"{k}={v}\n" for k, v in data.items())
    print(json.dumps(data))


if __name__ == "__main__":
    main()
