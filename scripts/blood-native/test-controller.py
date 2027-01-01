"""Exercise controller profile export and editing of a copy of a VIA layout."""

import json
import subprocess
import sys
import tempfile
from pathlib import Path

engine = Path(sys.argv[1]).resolve()
profile = (
    Path(__file__).resolve().parents[2] / "assets/controls/creator-micro.shortcuts.json"
)


def call(*args, ok=True):
    proc = subprocess.run(
        [engine, *args], capture_output=True, text=True, timeout=6, check=False
    )
    assert (proc.returncode == 0) == ok, (args, proc.returncode, proc.stderr)
    return proc.stdout


with tempfile.TemporaryDirectory() as tmp:
    root = Path(tmp)
    product = 0x574CE6E3
    original = {
        "vendorProductId": product,
        "name": "Creator Micro",
        "layers": [["KC_A"] * 16, ["KC_B"] * 16],
        "encoders": [
            [["KC_UP", "KC_DOWN"], ["KC_A", "KC_B"]],
            [["KC_VOLD", "KC_VOLU"], ["KC_C", "KC_D"]],
        ],
        "macros": ["leave this alone"],
        "future": {"anything": [True, 1234567890123456789012345, None, "Résumé"]},
    }
    backup = root / "original.json"
    output = root / "edited layout.json"
    assignments = root / "profile.json"
    call("export-controls", assignments)
    assert assignments.read_bytes() == profile.read_bytes()
    rules = json.loads(assignments.read_text())["assignments"]
    assert len(rules) == 18
    for layer in range(2):
        source = json.dumps(original)
        backup.write_text(source)
        call("patch-via", backup, output, str(layer))
        assert backup.read_text() == source
        patched = json.loads(output.read_text())
        expected = json.loads(source)
        for rule in rules:
            if "matrix" in rule:
                row, col = rule["matrix"]
                expected["layers"][layer][4 * row + col] = rule["keycode"]
        expected["encoders"][0][layer] = ["KC_LEFT", "KC_RGHT"]
        expected["encoders"][1][layer] = ["KC_F16", "KC_F17"]
        assert patched == expected, patched
        call("patch-via", backup, output, ok=False)
        call("patch-via", backup, backup, ok=False)
        assert (
            backup.read_text() == source and json.loads(output.read_text()) == expected
        )
        output.unlink()
    for invalid in [
        {"vendorProductId": 0},
        {"name": None},
        {"layers": []},
        {"layers": [["KC_A"] * 15]},
        {"layers": [[0] * 16]},
        {"encoders": None},
        {"encoders": [["KC_UP"]]},
        {"encoders": [[["a", "b"]], [["c", "d"]]]},
    ]:
        backup.write_text(json.dumps(original | invalid))
        call("patch-via", backup, output, ok=False)
        assert not output.exists()
    backup.write_text(json.dumps(original))
    for index in ["-1", "bad", "2", "65536"]:
        call("patch-via", backup, output, index, ok=False)
    del original["encoders"]
    for value in [original, original | {"encoders": []}]:
        backup.write_text(json.dumps(value))
        call("patch-via", backup, output)
        obj = json.loads(output.read_text())
        assert obj.get("encoders") == value.get("encoders")
        output.unlink()
    print(
        "Creator Micro profile, layers, encoder validation and no-clobber checks passed"
    )
