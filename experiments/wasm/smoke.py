"""Exercise the unpacked static bundle over HTTP in both browsers."""

from functools import partial
from http.server import SimpleHTTPRequestHandler, ThreadingHTTPServer
import sys
from threading import Thread

from playwright.sync_api import sync_playwright


def check(browser_type, url):
    # Firefox needs an X display for software WebGL 2 on the Linux runner.
    options = {"headless": False}
    if browser_type.name == "chromium":
        options = {
            "args": ["--use-angle=swiftshader", "--enable-unsafe-swiftshader"],
        }
    browser = browser_type.launch(**options)
    try:
        page = browser.new_page(viewport={"width": 800, "height": 520})
        page.set_default_timeout(10_000)
        errors = []
        page.on("pageerror", lambda error: errors.append(str(error)))
        page.on("console", lambda message: errors.append(message.text) if message.type == "error" else None)
        with page.expect_response("**/focus_wasm_bg.wasm") as wasm_response:
            page.goto(url)
        assert wasm_response.value.ok
        assert wasm_response.value.headers["content-type"] == "application/wasm"
        page.locator("#status").wait_for(state="hidden")

        canvas = page.locator("#editor")
        assert canvas.evaluate("(canvas) => canvas.getContext('webgl2') !== null")
        page.wait_for_function("document.querySelector('canvas').width === 800")
        canvas.click(position={"x": 85, "y": 35})
        page.keyboard.press("Home")

        # Wait for the next eframe repaint and browser composition before comparing.
        def capture():
            page.evaluate(
                "new Promise(resolve => requestAnimationFrame(() => requestAnimationFrame(resolve)))"
            )
            return page.screenshot(clip={"x": 0, "y": 0, "width": 520, "height": 120})

        initial = capture()
        page.keyboard.type("WASM smoke test ")
        assert capture() != initial, "Typing did not change the rendered text"

        page.keyboard.press("Home")
        before_selection = capture()
        page.keyboard.press("Shift+End")
        assert capture() != before_selection, "Selection did not change the rendered text"

        before_scroll = capture()
        page.mouse.wheel(0, 900)
        page.wait_for_timeout(300)  # ScrollArea animates wheel input.
        assert capture() != before_scroll, "Scrolling did not change the rendered text"

        page.set_viewport_size({"width": 640, "height": 400})
        page.wait_for_function("document.querySelector('canvas').width === 640")
        assert not errors, errors
        print(f"{browser_type.name} {browser.version}: WebGL 2, typing, selection, scrolling, and resize passed")
    finally:
        browser.close()


def main(directory):
    handler = partial(SimpleHTTPRequestHandler, directory=directory)
    with ThreadingHTTPServer(("127.0.0.1", 0), handler) as server:
        Thread(target=server.serve_forever, daemon=True).start()
        try:
            url = f"http://127.0.0.1:{server.server_port}/"
            with sync_playwright() as playwright:
                for browser_type in (playwright.chromium, playwright.firefox):
                    check(browser_type, url)
        finally:
            server.shutdown()


if __name__ == "__main__":
    main(sys.argv[1])
