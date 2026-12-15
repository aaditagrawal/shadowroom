#!/usr/bin/env python3
"""Exercise the installed or repository guide over file:// with Chromium offline."""

import argparse
import os
from pathlib import Path

from playwright.sync_api import expect, sync_playwright


def exercise(browser, path, width, height, javascript=True):
    context = browser.new_context(
        offline=True,
        reduced_motion="reduce",
        viewport={"width": width, "height": height},
        java_script_enabled=javascript,
    )
    page = context.new_page()
    page.set_default_timeout(4000)
    errors = []
    page.on("pageerror", lambda e: errors.append(str(e)))
    page.on(
        "console", lambda msg: errors.append(msg.text) if msg.type == "error" else None
    )
    page.on(
        "request",
        lambda r: (
            errors.append(r.url) if not r.url.startswith(("file:", "data:")) else None
        ),
    )
    # Don't replace the user's clipboard while testing a command.
    page.add_init_script("""
        Object.defineProperty(navigator, "clipboard", {
          value: { writeText: async (s) => { window.testCopy = s } }
        })
    """)
    page.goto(path.as_uri())
    assert not errors, errors
    get = page.locator
    if not javascript:
        expect(get("#install--first-install")).to_be_visible()
        expect(get("#install--linux-archive")).to_be_visible()
        expect(get("#install--macos")).to_be_visible()
        get("#import > summary").click()
        expect(get("#import--pick-the-source")).to_be_visible()
        context.close()
        print("Passed without JavaScript")
        return

    expect(get("html.ready")).to_have_count(1)
    assert page.evaluate(
        "document.fonts.ready.then(() => document.fonts.check('16px \"DM Sans\"'))"
    )
    assert page.evaluate("document.documentElement.scrollWidth <= innerWidth")
    get('[data-image="1"]').click()
    for key in ["p", "5", "ArrowRight", "ArrowRight", "p"]:
        page.keyboard.press(key)
    expect(get("#delivery")).to_have_text("IMG_2102.JPG, IMG_2104.JPG")
    expect(get("#next-step")).to_have_attribute("href", "#review--export-the-photos")
    page.keyboard.press("Control+z")
    expect(get("#delivery")).to_have_text("IMG_2102.JPG")
    get('[data-key="x"]').click()
    expect(get('[data-image="3"] .decision')).to_have_text("Reject")
    get('[data-key="reset"]').click()
    expect(get('[data-key="undo"]')).to_be_disabled()
    expect(get("#picked")).to_have_text("No picks yet")

    get("#right").click()
    expect(get("#left")).to_be_enabled()
    get("#left").click()
    expect(get("#left")).to_be_disabled()
    get(".capture").first.click()
    count = get(".capture").count()
    assert count == 10
    for i in range(count):
        expect(get("#viewer")).to_be_visible()
        expect(get("#viewer-heading")).to_contain_text(f"{i + 1} / {count}")
        expect(get("#full")).to_have_js_property("naturalWidth", 1344)
        assert page.evaluate("""() => {
            const rect = document.querySelector(".enlarged span").getBoundingClientRect()
            const frame = document.querySelector("#full").getBoundingClientRect()
            return rect.left >= frame.left && rect.right <= frame.right + 1 &&
                   rect.top >= frame.top && rect.bottom <= frame.bottom + 1
        }""")
        page.keyboard.press("ArrowRight")
    get("#locate").click()
    expect(get(".enlarged span")).to_be_hidden()
    get("#zoom").click()
    assert get("#full").bounding_box()["width"] == 1344
    get("#chapter-link").click()
    expect(get("#viewer")).not_to_be_visible()
    expect(get("#import--check-or-skip-a-range")).to_be_in_viewport()
    get("#import .shot").nth(1).click()
    expect(get("#viewer-heading")).to_contain_text("Check a second card")
    page.keyboard.press("Escape")
    expect(get("#viewer")).not_to_be_visible()
    page.keyboard.press("/")
    get("#query").fill("unavailable in library")
    page.keyboard.press("Enter")
    expect(get("#import--what-are-skipped-library-paths")).to_be_in_viewport()
    get("#import .shot").nth(3).click()
    expect(get("#viewer-heading")).to_contain_text("Find a missing copy")
    page.keyboard.press("Escape")

    get("#job").fill("Day  1 / North")
    get("#pattern").select_option("sequence")
    expect(get("#example")).to_have_text("Pictures/Day-1-North/Day-1-North-0001.JPG")
    get("#job").fill("CON")
    expect(get("#example")).to_have_text("Pictures/_CON/CON-0001.JPG")
    get("#job").fill(" / ? -- ")
    expect(get("#example")).to_contain_text("Enter a job code")
    get("#duplicates > summary").click()
    get("#flag-a").select_option(label="Unflagged")
    expect(get("#winner")).to_contain_text("Keep the copy in Second import.")
    get("#stars-a").select_option(label="5")
    expect(get("#winner")).to_contain_text("alphabetical order")
    get("#flag-a").select_option(label="Pick")
    expect(get("#winner")).to_contain_text("Keep the copy in Alps.")

    get('[data-platform="mac"]').click()
    expect(get("#install--first-install")).to_be_hidden()
    page.keyboard.press("/")
    get("#query").fill("nonexistentxyz")
    expect(get("#result-info")).to_contain_text("No matches")
    get("#query").fill("first install")
    page.keyboard.press("Enter")
    expect(get("#install--first-install")).to_be_visible()
    get("#install--first-install pre button").click()
    assert (
        page.evaluate("window.testCopy")
        == "sudo dnf copr enable aaditagrawal/apps\nsudo dnf install shadowroom"
    )
    page.keyboard.press("Control+k")
    get("#query").fill("video has no picture")
    page.keyboard.press("ArrowDown")
    page.keyboard.press("Enter")
    expect(get("#troubleshooting--the-video-has-no-picture .answer")).to_be_visible()
    page.keyboard.press("/")
    get("#query").fill("6003")
    page.keyboard.press("Enter")
    answer = get("#troubleshooting--a-photo-has-no-preview .answer")
    expect(answer).to_be_visible()
    answer.locator('a[href="#install--linux-archive"]').click()
    expect(get("#install--linux-archive")).to_be_visible()
    page.goto(path.as_uri() + "#install--appimage")
    expect(get("#install--appimage")).to_be_visible()

    # Open all chapters and force lazy images to load even below the fold.
    page.evaluate("""() => {
        document.querySelectorAll('details').forEach(d => d.open = true)
        document.querySelectorAll('img[src]').forEach(img => img.loading = 'eager')
    }""")
    get("img[src]").evaluate_all("images => Promise.all(images.map(i => i.decode()))")
    assert page.evaluate("document.documentElement.scrollWidth <= innerWidth")
    assert not errors, errors
    context.close()
    print(f"Passed at {width} × {height} offline")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "guide",
        type=Path,
        nargs="?",
        default=Path(__file__).resolve().parents[1] / "docs/guide/index.html",
    )
    args = parser.parse_args()
    with sync_playwright() as pw:
        browser = pw.chromium.launch(
            args=["--disable-gpu"], executable_path=os.environ.get("CHROME_PATH")
        )
        for width, height in [(1440, 900), (768, 1024), (390, 844), (320, 568)]:
            exercise(browser, args.guide.resolve(), width, height)
        exercise(browser, args.guide.resolve(), 768, 1024, javascript=False)
        browser.close()


if __name__ == "__main__":
    main()
