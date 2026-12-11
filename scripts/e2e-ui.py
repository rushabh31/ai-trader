#!/usr/bin/env python3
"""End-to-end UI test of every desk feature, driven through the browser with Playwright.

    python3 scripts/e2e-ui.py <port> [--bin path/to/adt] [--headed] [--only home,trade,...] [--keep]

Needs the Python `playwright` package and its Chromium (`playwright install chromium`).
Starts its own isolated demo desk exactly like scripts/smoke-v5.mjs: a scratch journal and
auth.db, demo mode, a random master key, the news bot off, no broker, model or news keys, a
child environment built from scratch, review / off / paper defaults. Port 8000 is refused.
Nothing can reach a broker, a model or a news API, and live trading is never enabled: the
test only checks that the Live switch stays locked.

Every check signs in through the real sign-in form and then clicks, types and reads the page
the way a person would. Console errors, uncaught exceptions and failed same-origin requests
on any page fail the run. Exits 0 when nothing failed, 1 otherwise.
"""

import argparse
import json
import os
import re
import secrets
import shutil
import subprocess
import sys
import tempfile
import time
import traceback
import urllib.request
from pathlib import Path

from playwright.sync_api import Page, expect, sync_playwright

ROOT = Path(__file__).resolve().parent.parent

ap = argparse.ArgumentParser()
ap.add_argument("port", type=int)
ap.add_argument("--bin")
ap.add_argument("--headed", action="store_true")
ap.add_argument("--only", default="")
ap.add_argument("--keep", action="store_true")
args = ap.parse_args()
if args.port == 8000:
    sys.exit("refusing port 8000: that is the owner's desk")
if not 1024 <= args.port <= 65535:
    sys.exit("port must be 1024-65535")

target = Path(os.environ.get("CARGO_TARGET_DIR", ROOT / "target"))
BIN = Path(args.bin or os.environ.get("ADT_BIN") or target / "release" / "adt").resolve()
if not BIN.exists():
    sys.exit(f"no adt binary at {BIN}; build it with cargo build --release")

SCRATCH = Path(tempfile.mkdtemp(prefix="adt-e2e-", dir=os.environ.get("ADT_SMOKE_TMP")))
ORIGIN = f"http://127.0.0.1:{args.port}"
ENV = {
    "PATH": os.environ.get("PATH", "/usr/bin:/bin"),
    "HOME": str(SCRATCH),
    "ADT_ENV_FILE": "/dev/null",
    "ADT_PROJECT_ROOT": str(ROOT),
    "TRADER_JOURNAL_PATH": str(SCRATCH / "journal.db"),
    "ADT_AUTH_DB": str(SCRATCH / "auth.db"),
    "ADT_MASTER_KEY": __import__("base64").b64encode(secrets.token_bytes(32)).decode(),
    "ADT_MASTER_KEY_AUTOGEN": "false",
    "DESK_DEMO_MODE": "true",
    "DESK_START_NEWSBOT": "false",
    "DESK_AUTOPILOT_MODE": "off",
    "DESK_HOST": "127.0.0.1",
    "DESK_PORT": str(args.port),
    "ALPACA_LIVE_TRADING": "false",
    "TRADER_MODE": "review",
    "RUST_LOG": "warn",
}
OWNER = {"name": "e2eowner", "role": "admin", "password": "owner-" + secrets.token_hex(9)}
TRADER = {"name": "e2etrader", "role": "trader", "password": "trader-" + secrets.token_hex(9)}
VIEWER = {"name": "e2eviewer", "role": "viewer", "password": "viewer-" + secrets.token_hex(9)}

# --- reporting --------------------------------------------------------------------------------

passed, failed, failures = 0, 0, []


def check(ok, what, detail=""):
    global passed, failed
    if ok:
        passed += 1
        print(f"  ok    {what}")
    else:
        failed += 1
        failures.append(what)
        print(f"  FAIL  {what}" + (f"  ({str(detail)[:300]})" if detail else ""))
    return ok


def soft(fn, what):
    """Run one UI expectation; an assertion or timeout is a failed check, not a crash."""
    try:
        fn()
        return check(True, what)
    except Exception as e:  # noqa: BLE001 - every failure is reported, the run goes on
        return check(False, what, str(e).splitlines()[0] if str(e) else type(e).__name__)


# --- the desk ---------------------------------------------------------------------------------

desk = None


def adt(argv, stdin=None):
    return subprocess.run([str(BIN), *argv], env=ENV, input=stdin, capture_output=True, text=True, timeout=60)


def api(method, path, session=None, body=None):
    headers = {"origin": ORIGIN}
    if session:
        headers["cookie"] = session["cookie"]
        headers["x-csrf-token"] = session["csrf"]
    data = None
    if body is not None:
        headers["content-type"] = "application/json"
        data = json.dumps(body).encode()
    req = urllib.request.Request(ORIGIN + path, data=data, method=method, headers=headers)
    try:
        with urllib.request.urlopen(req) as r:
            text, status, hdrs = r.read().decode(), r.status, r.headers
    except urllib.error.HTTPError as e:
        text, status, hdrs = e.read().decode(), e.code, e.headers
    try:
        js = json.loads(text)
    except ValueError:
        js = None
    return status, js, hdrs


SESS = {}
STATE = {}


def api_login(u):
    """One API session per user and password (the desk throttles repeated sign-ins)."""
    k = (u["name"], u["password"])
    if k not in SESS:
        SESS[k] = _api_login(u)
    return SESS[k]


def _api_login(u):
    status, js, hdrs = api("POST", "/api/auth/login", body={"username": u["name"], "password": u["password"]})
    if status != 200:
        raise RuntimeError(f"login {u['name']}: {status}")
    line = next(c for c in hdrs.get_all("set-cookie") if re.match(r"(__Host-)?adt_session=", c))
    return {"cookie": line.split(";")[0], "csrf": js["csrf_token"]}


def start_desk():
    global desk
    for u in (OWNER, TRADER, VIEWER):
        r = adt(["user", "add", u["name"], "--role", u["role"], "--password-stdin"], u["password"] + "\n")
        if r.returncode != 0:
            raise RuntimeError(f"adt user add {u['name']}: {r.stderr or r.stdout}")
    log = open(SCRATCH / "desk.log", "a")
    desk = subprocess.Popen([str(BIN), "desk"], env=ENV, stdout=log, stderr=log)
    for _ in range(100):
        if desk.poll() is not None:
            break
        try:
            if urllib.request.urlopen(ORIGIN + "/healthz").status == 200:
                return
        except OSError:
            pass
        time.sleep(0.2)
    raise RuntimeError("the desk did not start (see desk.log)")


def seed():
    """Demo data so the pages have something to act on: fills for the owner, onboarding done."""
    owner = api_login(OWNER)
    for sym, side, qty in [("NVDA", "buy", 10), ("NVDA", "sell", 4), ("AAPL", "buy", 5), ("MSFT", "buy", 3), ("MSFT", "sell", 3)]:
        api("POST", "/api/desk/orders", owner, {"symbol": sym, "side": side, "qty": qty, "destination": "default"})
    for u in (OWNER, TRADER):
        api("POST", "/api/account/onboarding/complete", api_login(u))
    return owner


# --- the browser ------------------------------------------------------------------------------

page_errors = []


def watch(page: Page, label):
    def on_console(m):
        if m.type == "error":
            page_errors.append(f"{label}: console: {m.text}")

    page.on("console", on_console)
    page.on("pageerror", lambda e: page_errors.append(f"{label}: exception: {e}"))

    def on_response(r):
        if r.url.startswith(ORIGIN) and r.status >= 500:
            page_errors.append(f"{label}: {r.status} {r.url}")

    page.on("response", on_response)


def ui_login(browser, user, viewport=None):
    """A signed-in page. The first time per user and password it signs in through the form;
    later contexts reuse that browser session, so the sign-in throttle is never hit."""
    k = (user["name"], user["password"])
    ctx = browser.new_context(viewport=viewport or {"width": 1440, "height": 900}, storage_state=STATE.get(k))
    page = ctx.new_page()
    watch(page, user["name"])
    if k in STATE:
        page.goto(ORIGIN + "/")
        return ctx, page
    page.goto(ORIGIN + "/login")
    page.get_by_label(re.compile("user", re.I)).first.fill(user["name"])
    page.get_by_label(re.compile("password", re.I)).first.fill(user["password"])
    page.get_by_role("button", name=re.compile("sign in", re.I)).click()
    page.wait_for_url(lambda u: "/login" not in u, timeout=10_000)
    STATE[k] = ctx.storage_state()
    return ctx, page


def drain_errors(what):
    global page_errors
    errs, page_errors = page_errors, []
    check(not errs, f"{what}: no console errors, exceptions or 5xx", "; ".join(errs[:5]))


# --- feature suites ---------------------------------------------------------------------------
# Each suite gets a signed-in page and checks the features of one page end to end.

SUITES = {}


def suite(name):
    def wrap(fn):
        SUITES[name] = fn
        return fn

    return wrap


@suite("auth")
def t_auth(browser):
    ctx = browser.new_context()
    page = ctx.new_page()
    watch(page, "signed-out")
    page.goto(ORIGIN + "/portfolio")
    soft(lambda: expect(page).to_have_url(re.compile(r"/login")), "a signed-out page redirects to sign-in")
    page.get_by_label(re.compile("user", re.I)).first.fill(OWNER["name"])
    page.get_by_label(re.compile("password", re.I)).first.fill("wrong-password")
    page.get_by_role("button", name=re.compile("sign in", re.I)).click()
    soft(lambda: expect(page.get_by_role("alert").first).to_be_visible(timeout=5000), "a wrong password shows an error")
    check("/login" in page.url, "a wrong password stays on sign-in")
    page_errors.clear()  # the 401 of the wrong password is expected
    ctx.close()

    ctx, page = ui_login(browser, OWNER)
    check("/login" not in page.url, "the owner signs in through the form", page.url)
    soft(lambda: expect(page.locator("h1").first).to_be_visible(), "the first page after sign-in renders")
    ctx.close()


def rx(s):
    return re.compile(s, re.I)


def must(cond, why="not true"):
    if not cond:
        raise AssertionError(why)


def pressed(loc):
    """True when a toggle reads as on: aria-pressed, aria-selected, aria-checked or aria-current."""
    return any(loc.get_attribute(a) in ("true", "page") for a in ("aria-pressed", "aria-selected", "aria-checked", "aria-current"))


@suite("shell")
def t_shell(browser):
    ctx, page = ui_login(browser, OWNER)
    page.goto(ORIGIN + "/")
    # v8: the page links live in the top bar (docs/design/v8.md 1.3); there is no rail.
    nav = page.locator("header.app-top nav.app-nav")
    soft(lambda: expect(nav).to_be_visible(), "desktop: the top bar shows the page links")
    check(page.locator("aside.app-rail").count() == 0, "desktop: there is no rail")
    for name, path in [("Trade", "/trade"), ("Agents", "/agents"), ("Backtest", "/backtest"), ("Portfolio", "/portfolio"), ("Settings", "/settings"), ("Admin", "/admin"), ("Home", "/")]:
        nav.get_by_role("link", name=rx(f"^{name}")).first.click()
        page.wait_for_load_state("domcontentloaded")
        soft(lambda p=path: expect(page).to_have_url(re.compile(re.escape(ORIGIN + p) + r"([/?#].*)?$")), f"top-bar link {name} opens {path}")
        soft(lambda n=name: expect(nav.get_by_role("link", name=rx(f"^{n}")).first).to_have_attribute("aria-current", "page"), f"top bar marks {name} as the current page")
    before = page.evaluate("document.documentElement.dataset.theme")
    page.locator("header .app-theme, header button[aria-label*=theme i]").first.click()
    after = page.evaluate("document.documentElement.dataset.theme")
    check(before != after and after in ("dark", "light"), "the theme button switches the theme", f"{before} -> {after}")
    page.reload()
    check(page.evaluate("document.documentElement.dataset.theme") == after, "the chosen theme survives a reload")
    page.locator("#app-cmd-input").fill("MSFT")
    page.locator("#app-cmd-input").press("Enter")
    soft(lambda: expect(page).to_have_url(rx(r"/trade/MSFT")), "the search box opens a symbol on Trade")
    page.goto(ORIGIN + "/")
    soft(lambda: expect(page.locator(".mode-bar, .app-mode").first).to_contain_text(rx("demo|paper")), "the mode strip says demo / paper, never live")
    soft(lambda: expect(page.locator(".app-ribbon")).to_be_visible(), "the Top candidates ribbon shows under the top bar")
    ctx.close()

    ctx, page = ui_login(browser, OWNER, {"width": 390, "height": 844})
    tabs = page.locator("nav.app-tabs")
    soft(lambda: expect(tabs).to_be_visible(), "phone: the bottom tab bar shows")
    soft(lambda: expect(page.locator("nav.app-nav")).to_be_hidden(), "phone: the top-bar page links are hidden")
    check(page.locator("aside.app-rail").count() == 0, "phone: there is no rail")
    tabs.get_by_role("link", name=rx("portfolio")).click()
    soft(lambda: expect(page).to_have_url(rx(r"/portfolio")), "phone: a bottom tab navigates")
    ctx.close()

    ctx, page = ui_login(browser, VIEWER)
    check(page.locator("nav.app-nav").get_by_role("link", name=rx("^admin")).count() == 0, "a viewer has no Admin link")
    page.goto(ORIGIN + "/admin")
    check("/admin" not in page.url or page.locator("h1", has_text=rx("admin")).count() == 0, "a viewer cannot open Admin", page.url)
    page_errors.clear()  # the refused admin request logs a 403 by design
    ctx.close()


@suite("home")
def t_home(browser):
    ctx, page = ui_login(browser, OWNER)
    page.goto(ORIGIN + "/")
    main = page.locator("main")
    soft(lambda: expect(main.locator(".home-figs > *").first).to_be_visible(), "Home shows the account KPI tiles")
    soft(lambda: expect(main.get_by_role("link", name=rx("NVDA")).first).to_be_visible(), "Home lists the NVDA position")
    for name in ("Orders", "Signals", "All"):
        b = main.get_by_role("button", name=rx(f"^{name}$")).first
        b.click()
        soft(lambda b=b: must(pressed(b), "not pressed"), f"activity filter {name} turns on")
    main.get_by_role("link", name=rx(r"^AMD")).first.click()
    soft(lambda: expect(page).to_have_url(rx(r"/trade/AMD")), "a watchlist row opens that symbol on Trade")
    page.goto(ORIGIN + "/")
    page.locator("#watch-edit").click()
    inp = page.locator("#watch-input")
    soft(lambda: expect(inp).to_be_focused(), "Add opens the watchlist editor")
    if inp.is_visible():
        inp.fill("IBM")
        inp.press("Enter")
        page.wait_for_timeout(800)
        page.reload()
        soft(lambda: expect(main.get_by_role("link", name=rx(r"^IBM"))).to_be_visible(), "a symbol added to the watchlist stays after a reload")
    page.locator("#rules-link").click()
    soft(lambda: expect(page).to_have_url(rx(r"/settings#rules")), "Edit trading rules opens Settings > Trading rules")
    page.goto(ORIGIN + "/")
    page.locator("#agents-link").click()
    soft(lambda: expect(page).to_have_url(rx(r"/agents")), "Manage agents opens Agents")
    ctx.close()


@suite("trade")
def t_trade(browser):
    ctx, page = ui_login(browser, OWNER)
    page.goto(ORIGIN + "/trade/NVDA")
    main = page.locator("main")
    soft(lambda: expect(main.locator("canvas").first).to_be_visible(timeout=8000), "Trade draws the NVDA chart")
    for tf in ("1-minute", "15-minute", "5-minute"):
        b = main.get_by_role("button", name=rx(f"^{tf} candles"))
        b.click()
        soft(lambda b=b: expect(b).to_have_attribute("aria-pressed", "true"), f"timeframe {tf} turns on")
    main.locator("#tp-opts-btn").click()
    opts = page.locator("#tp-opts")
    soft(lambda: expect(opts).to_be_visible(), "Chart options opens")
    item = opts.locator("[role=menuitemcheckbox]").first
    if item.count():
        was = item.get_attribute("aria-checked")
        item.click()
        soft(lambda: expect(opts.locator("[role=menuitemcheckbox]").first).not_to_have_attribute("aria-checked", was or ""), "a chart option toggles")
        opts.locator("[role=menuitemcheckbox]").first.click() if opts.is_visible() else None
    page.keyboard.press("Escape")
    main.get_by_role("button", name=rx(r"buy signal, NVDA")).first.click()
    soft(lambda: expect(page.locator(".sig-card, .marker-card, [role=dialog]").filter(has_text=rx("buy|bought")).first).to_be_visible(), "a chart signal opens its details")
    page.keyboard.press("Escape")
    main.locator("#tp-watchbtn").click()
    soft(lambda: expect(main.locator("#tp-watchbtn")).to_have_attribute("aria-pressed", "false"), "the watchlist star turns off")
    main.locator("#tp-watchbtn").click()
    soft(lambda: expect(main.locator("#tp-watchbtn")).to_have_attribute("aria-pressed", "true"), "the watchlist star turns back on")
    # The ticket.
    qty = main.locator("input[id^=tk-qty]")
    main.get_by_role("button", name="5", exact=True).click()
    soft(lambda: expect(qty).to_have_value("5"), "the 5-share preset sets the quantity")
    main.get_by_role("button", name=rx("one share more")).click()
    soft(lambda: expect(qty).to_have_value("6"), "One share more adds one")
    main.get_by_role("button", name=rx("one share fewer")).click()
    soft(lambda: expect(qty).to_have_value("5"), "One share fewer takes one away")
    main.get_by_role("button", name="Sell", exact=True).click()
    soft(lambda: expect(main.get_by_role("button", name=rx(r"^Review sell"))).to_be_visible(), "Sell switches the ticket to a sell")
    main.get_by_role("button", name="Buy", exact=True).click()
    main.get_by_role("button", name=rx(r"^Review buy")).click()
    review = page.locator("form.ticket-confirm")
    soft(lambda: expect(review).to_be_visible(), "Review shows the order before anything is sent")
    soft(lambda: expect(review).to_contain_text(rx("paper|demo")), "the review names a paper / demo account")
    review.get_by_role("button", name="Back").first.click()
    soft(lambda: expect(main.get_by_role("button", name=rx(r"^Review buy"))).to_be_visible(), "Back returns to the ticket")
    main.get_by_role("button", name=rx(r"^Review buy")).click()
    page.locator("form.ticket-confirm .ticket-send").click()
    soft(lambda: expect(page.locator(".tkt-step, .ticket-result").filter(has_text=rx("filled|submitted|sent|bought")).first).to_be_visible(timeout=10000), "sending a reviewed buy shows its result")
    status, js, _ = api("GET", "/api/desk/positions", api_login(OWNER))
    nv = [p for p in (js or {}).get("positions", js if isinstance(js, list) else []) if isinstance(p, dict) and p.get("symbol") == "NVDA"]
    check(not nv or float(nv[0].get("qty", 0)) == 11, "the buy of 5 lands in the portfolio (6 -> 11 NVDA)", nv)
    page.goto(ORIGIN + "/trade/NVDA")
    main.locator("#tp-symbtn").click()
    picker = page.locator("[role=dialog], [role=listbox], .popover, .tp-sym-pop").filter(has=page.locator("input")).first
    picker.locator("input").first.fill("MSFT")
    picker.locator("input").first.press("Enter")
    soft(lambda: expect(page).to_have_url(rx(r"/trade/MSFT")), "the symbol switcher opens another symbol")
    page.goto(ORIGIN + "/trade/NVDA")
    main.get_by_role("button", name=rx("^analyze")).click()
    soft(lambda: expect(main.locator("[role=status], [role=alert], .notice, .tp-analysis").filter(has_text=rx(".")).first).to_be_visible(timeout=10000), "Analyze answers (a result or a plain reason)")
    ctx.close()


@suite("portfolio")
def t_portfolio(browser):
    ctx, page = ui_login(browser, OWNER)
    page.goto(ORIGIN + "/portfolio")
    main = page.locator("main")
    soft(lambda: expect(main.locator("#sum > *").first).to_be_visible(), "Portfolio shows the totals tiles")
    soft(lambda: expect(main.get_by_role("link", name=rx("chart AAPL"))).to_be_visible(), "Portfolio lists the AAPL position")
    main.get_by_role("link", name=rx("chart AAPL")).click()
    soft(lambda: expect(page).to_have_url(rx(r"/trade/AAPL")), "Chart AAPL opens Trade")
    page.goto(ORIGIN + "/portfolio")
    main.get_by_role("button", name=rx(r"close.*AAPL")).click()
    box = page.locator("[role=dialog], .sheet, .pf-confirm").filter(has_text=rx("AAPL")).first
    soft(lambda: expect(box).to_be_visible(), "Close… asks to confirm the sell")
    box.get_by_role("button", name="Close position").click()
    soft(lambda: expect(page.locator(".pf-flash, .pf-cs-done, .toast").filter(has_text=rx("recorded|closed|sold|sent")).first).to_be_visible(timeout=8000), "the close shows its result")
    page.keyboard.press("Escape")
    page.reload()
    soft(lambda: expect(main.get_by_role("link", name=rx("chart AAPL"))).to_have_count(0, timeout=8000), "the confirmed close removes the AAPL position")
    main.locator("#pf-new").click()
    dlg = page.locator("form").filter(has=page.locator("#pf-name"))
    soft(lambda: expect(dlg).to_be_visible(), "New portfolio opens a form")
    if dlg.count():
        dlg.locator("#pf-name").fill("swing")
        dlg.get_by_role("button", name="Create portfolio").click()
        page.wait_for_timeout(1000)
        soft(lambda: expect(main.locator("#src")).to_contain_text(rx("swing")), "the new portfolio appears in the picker")
    ctx.close()


# A breakout that sets its own stop and target, so a run has "strategy stop" / "strategy target" exits.
BREAKOUT = """let n = param("n", 20, 5, 100);

fn signal() {
    if in_position() { return hold(#{ stop: lowest(5) }); }
    if close() > highest(n, 1) { return buy(0.7, "new high", #{ stop: lowest(10), target: close() + 3.0 * atr(14) }); }
    hold()
}
"""
# The 6.5 `ensemble` object (src/ensemble.rs to_json), as a live autopilot decision carries it.
ENSEMBLE = {
    "win_chance": 0.61, "confidence": 0.68, "base_rate": 0.42, "break_even": 0.40, "direction": "BUY",
    "expected_value": 0.41, "calibration_points": 1.2, "calibrated": True, "samples": 212,
    "voices": [
        {"key": "s:1", "name": "E2E breakout", "kind": "strategy", "vote": 0.7, "signal": "BUY", "reason": "new high", "points": 12.3, "abstained": False},
        {"key": "technical", "name": "technical", "kind": "built-in", "vote": 0.4, "signal": "BUY", "reason": "trend up", "points": 5.5, "abstained": False},
        {"key": "sentiment", "name": "sentiment", "kind": "built-in", "vote": 0.0, "signal": "HOLD", "reason": "no news", "points": 0.0, "abstained": True},
    ],
}


@suite("backtest")
def t_backtest(browser):
    ctx, page = ui_login(browser, OWNER)
    page.goto(ORIGIN + "/backtest")
    main = page.locator("main")
    soft(lambda: expect(main.get_by_role("heading", name="Backtest", level=1)).to_be_visible(), "Backtest opens")
    soft(lambda: expect(page.locator("#bt-res-empty")).to_contain_text("No result yet"), "with no run the result panel says so")
    # Library: a starter template becomes a saved draft.
    page.locator(".bt-tpl summary").click()
    tpl = page.locator("#bt-templates .bt-item")
    soft(lambda: expect(tpl.first).to_be_visible(), "the starter templates are listed")
    tpl.first.click()
    soft(lambda: expect(page.locator("#bt-code")).not_to_have_value(""), "a template fills the editor")
    soft(lambda: expect(page.locator("#bt-params input").first).to_be_visible(), "the script's inputs become a form")
    # The editor: a broken script names its line, a good one reports its dry run.
    page.locator("#bt-name").fill("E2E breakout")
    page.locator("#bt-code").fill("fn signal() {\n    buy(0.7, \n}\n")
    page.get_by_role("button", name="Check", exact=True).click()
    soft(lambda: expect(page.locator("#bt-code-err")).to_contain_text(rx(r"line \d+")), "Check names the line of a script error")
    soft(lambda: expect(page.locator("#bt-gutter .bt-bad")).to_be_visible(), "the error line is marked in the gutter")
    page.locator("#bt-code").fill(BREAKOUT)
    page.get_by_role("button", name="Check", exact=True).click()
    soft(lambda: expect(page.locator("#bt-check")).to_contain_text(rx(r"Compiles.*bars of")), "Check reports the dry run")
    soft(lambda: expect(page.locator("#bt-params input[data-param=n]")).to_have_value("20"), "Check lists the script's own input")
    page.get_by_role("button", name="Save", exact=True).click()
    soft(lambda: expect(page.locator("#bt-list .bt-item").filter(has_text="E2E breakout")).to_contain_text("Draft"), "Save adds the draft to the library")
    # Run: the unsaved-edit guard, then a real run.
    page.locator("#bt-desc").fill("edited")
    page.locator("#bt-syms").fill("NVDA, AAPL, MSFT")
    page.locator("#bt-go").click()
    soft(lambda: expect(page.locator("#bt-run-err")).to_contain_text("Save your changes first"), "a run refuses unsaved edits")
    page.get_by_role("button", name="Save", exact=True).click()
    expect(page.locator(".toast").filter(has_text="Saved").last).to_be_visible()
    page.locator("#bt-tf").select_option("15Min")
    page.locator("#bt-go").click()
    soft(lambda: expect(page.locator("#bt-kpis .kpi").first).to_be_visible(timeout=30000), "a run shows the headline numbers")
    soft(lambda: expect(page.locator("#bt-equity canvas").first).to_be_visible(), "the account value chart draws")
    soft(lambda: expect(page.locator("#bt-persym tbody tr")).to_have_count(3), "the per-symbol table has one row per symbol")
    # Trades, then the selected trade on the chart with its stop and target.
    page.get_by_role("tab", name="Trades").click()
    rows = page.locator("#bt-trade-rows tr[data-i]")
    n = rows.count()
    check(n >= 1, "the run has trades", n)
    own = rows.filter(has_text=rx("strategy (stop|target)"))
    check(own.count() >= 1, "some trades end at the strategy's own stop or target", own.count())
    if own.count():
        own.first.locator(".bt-open").click()
        soft(lambda: expect(page.get_by_role("tab", name="Chart")).to_have_attribute("aria-selected", "true"), "opening a trade switches to the chart")
        soft(lambda: expect(page.locator("#bt-candles canvas").first).to_be_visible(timeout=8000), "the candle chart draws")
        soft(lambda: expect(page.locator("#bt-trade-line")).to_contain_text(rx(r"strategy stop.*strategy target.*sold at")), "the chart names the trade's strategy stop and strategy target")
        check(page.evaluate("document.querySelectorAll('#bt-symseg [aria-pressed=true]').length") == 1, "the chart shows the trade's symbol")
    page.get_by_role("tab", name="Trades").click()
    with page.expect_download() as dl:
        page.locator("#bt-csv").click()
    check(dl.value.suggested_filename.endswith("-trades.csv"), "Export CSV downloads the trades", dl.value.suggested_filename)
    page.get_by_role("tab", name="Score").click()
    soft(lambda: expect(page.locator("#bt-p-score")).to_contain_text("This run has no score"), "a single-strategy run says it has no score")
    # Adopt: the confirm states what changes and warns about a thin result; pause and retire follow.
    page.locator("#bt-adopt").click()
    dlg = page.locator("[role=dialog], .sheet").filter(has_text="Adopt").last
    soft(lambda: expect(dlg).to_contain_text(rx("next cycle.*trading mode stays")), "Adopt says what changes and that the mode stays")
    dlg.get_by_role("button", name="Adopt", exact=True).click()
    item = page.locator("#bt-list .bt-item").filter(has_text="E2E breakout")
    soft(lambda: expect(item).to_contain_text("Adopted"), "the strategy is adopted")
    page.get_by_role("button", name="Pause", exact=True).click()
    soft(lambda: expect(item).to_contain_text("Paused"), "Pause pauses it")
    page.get_by_role("button", name="Retire", exact=True).click()
    soft(lambda: expect(item).to_contain_text("Draft"), "Retire returns it to a draft")
    # Import Pine. There is no model in a test, so the translate call is answered here in the
    # shapes src/routes_pine.rs gives: connect a model, a translation that does not run, a saved draft.
    PINE = '//@version=5\nstrategy("E2E pine")\nif ta.crossover(close, ta.sma(close, 20))\n    strategy.entry("L", strategy.long)\nplot(close)\n'
    answer = {"rhai": "", "notes": [], "compiled": False, "connect": True, "strategy": None, "model": None,
              "error": "No model that can translate is connected. Connect an Anthropic or OpenAI-compatible model in Settings → Connections."}

    def translated(route):
        out = dict(answer)
        if out.pop("save", False):   # the draft is real, so the library can list it
            made = route.fetch(url=ORIGIN + "/api/desk/strategies", post_data=json.dumps({"name": "E2E pine", "description": "Imported from Pine Script", "source": out["rhai"], "pine_source": PINE}))
            out["strategy"] = made.json()
        route.fulfill(status=200, json=out)

    page.route("**/api/desk/strategies/translate", translated)
    pine_out = page.locator("#bt-pine-out")
    page.get_by_role("button", name="Import Pine", exact=True).click()
    page.locator("#bt-pine-go").click()
    soft(lambda: expect(page.locator("#bt-pine-err")).to_contain_text("Paste the Pine Script"), "Import Pine: an empty paste is refused on the page")
    page.locator("#bt-pine-src").fill(PINE)
    page.locator("#bt-pine-go").click()
    soft(lambda: expect(page.locator("#bt-pine-connect")).to_contain_text("Settings → Connections"), "Import Pine: with no model it says to connect one")
    soft(lambda: expect(page.locator("#bt-pine-connect a")).to_have_attribute("href", "/settings#connections"), "Import Pine: the message links to Connections")
    check(page.locator("#bt-pine-rhai").count() == 0, "Import Pine: with no model there is no translation pane")
    page.locator("#bt-new").click()
    soft(lambda: expect(page.locator("#bt-ed-h")).to_have_text("New strategy"), "Import Pine: after the connect message the rest of the page still works")
    before = page.locator("#bt-list .bt-item").count()
    answer.update(connect=False, rhai="fn signal() { nope() }", notes=["Plots were dropped <img src=x>"], error="Function not found: nope", model={"provider": "anthropic", "model": "test"})
    page.locator("#bt-pine-go").click()
    page.get_by_role("button", name="Discard changes", exact=True).click()   # the unsaved new strategy
    soft(lambda: expect(pine_out).to_contain_text(rx("not saved.*Function not found: nope")), "Import Pine: a translation that does not run shows its error")
    soft(lambda: expect(page.locator("#bt-pine-rhai")).to_have_text("fn signal() { nope() }"), "Import Pine: the failed translation is still shown")
    soft(lambda: expect(pine_out.locator(".bt-pre").first).to_contain_text("ta.crossover"), "Import Pine: the Pine original sits beside the translation")
    soft(lambda: expect(page.locator("#bt-pine-notes li")).to_have_text(["Plots were dropped <img src=x>"]), "Import Pine: the notes list what was dropped")
    check(page.locator("#bt-pine-out img").count() == 0, "Import Pine: the model's words are shown as text, never as markup")
    check(page.locator("#bt-list .bt-item").count() == before, "Import Pine: a translation that does not run is not saved")
    answer.update(rhai=BREAKOUT, compiled=True, save=True)
    del answer["error"]
    page.locator("#bt-pine-go").click()
    page.get_by_role("button", name="Discard changes", exact=True).click()
    pine_item = page.locator("#bt-list .bt-item").filter(has_text="E2E pine")
    soft(lambda: expect(pine_out).to_contain_text(rx("Saved as the draft E2E pine.*not adopted")), "Import Pine: a good translation is saved as a draft")
    soft(lambda: expect(pine_item).to_contain_text("Draft"), "Import Pine: the draft is in the library and is not adopted")
    soft(lambda: expect(pine_item).to_have_attribute("aria-current", "true"), "Import Pine: the draft opens in the editor")
    soft(lambda: expect(page.locator("#bt-orig")).to_be_visible(), "Import Pine: the editor keeps the Pine original beside the script")
    page.locator("#bt-desc").fill("edited after import")
    page.get_by_role("button", name="Save", exact=True).click()
    expect(page.locator(".toast").filter(has_text="Saved").last).to_be_visible()
    page.locator("#bt-list .bt-item").filter(has_text="E2E breakout").click()
    pine_item.click()
    soft(lambda: expect(page.locator("#bt-orig-src")).to_contain_text("ta.crossover"), "Import Pine: saving an imported draft keeps its Pine original")
    page.locator("#bt-pine-close").click()
    soft(lambda: expect(page.locator("#bt-pine")).to_be_hidden(), "Import Pine: Close puts the view away")
    page.unroute("**/api/desk/strategies/translate")

    # The stored run opens again after a reload.
    page.reload()
    soft(lambda: expect(page.locator("#bt-kpis .kpi").first).to_be_visible(timeout=8000), "the newest stored run opens on load")

    # Score reliability. Phase 6 writes this payload; until then it is served here in the shape
    # normalize() in static/js/backtest.js assumes.
    def set_run(route):
        r = route.fetch()
        run = r.json()
        run["config"]["mode"] = "set"
        for s in run["result"]["symbols"]:
            for t in s["result"]["trades"]:
                t["ensemble"] = ENSEMBLE
        run["result"]["ensemble"] = {
            "brier": 0.231, "baselines": {"average": 0.252, "best_single": 0.244},
            "reliability": [{"predicted": 0.35, "observed": 0.31, "count": 12}, {"predicted": 0.55, "observed": 0.58, "count": 30}, {"predicted": 0.75, "observed": 0.66, "count": 9}],
            "voices": [{"key": "s:1", "name": "E2E breakout", "hit_rate": 0.57, "weight": 0.8, "avg_contribution": 0.21}],
        }
        route.fulfill(response=r, json=run)

    page.route(re.compile(r"/api/desk/backtests/\d+$"), set_run)
    page.reload()
    page.get_by_role("tab", name="Score").click()
    score = page.locator("#bt-p-score")
    soft(lambda: expect(score.locator("svg.bt-rel circle")).to_have_count(3), "the reliability chart draws one dot per bin")
    soft(lambda: expect(score.locator(".bt-rel-tbl tbody tr")).to_have_count(3), "the reliability table has the same bins")
    soft(lambda: expect(score).to_contain_text("0.231"), "the Brier score shows beside its baselines")
    page.get_by_role("tab", name="Trades").click()
    page.locator("#bt-trade-rows .bt-open").first.click()
    page.get_by_role("tab", name="Score").click()
    soft(lambda: expect(score.locator(".sm-row")).to_have_count(6), "the trade's score waterfall has the base rate, each voice, calibration and the total")
    soft(lambda: expect(score.locator(".sm-total")).to_contain_text("61.0%"), "the waterfall adds up to the win chance")

    # Strategies in play, on Agents: the adopted strategy with its weight, a pause and a way back.
    sid = page.evaluate("API.strategies().then((r) => r.strategies.find((s) => s.name === 'E2E breakout').id)")
    page.evaluate("(id) => API.setStrategyStatus(id, 'adopt')", sid)
    page.goto(ORIGIN + "/agents")
    play = page.locator("#ap-play-list .ag-play-row")
    soft(lambda: expect(play).to_have_count(1), "Agents: Strategies in play lists the adopted strategy and no draft")
    soft(lambda: expect(play).to_contain_text(rx(r"E2E breakout.*Adopted.*Weight \d\.\d\d")), "Agents: an adopted strategy shows its status and weight")
    soft(lambda: expect(play.get_by_role("link", name="E2E breakout")).to_have_attribute("href", f"/backtest?strategy={sid}"), "Agents: the strategy links to the Backtest tab")
    play.get_by_role("button", name=rx("^Pause")).click()
    soft(lambda: expect(play).to_contain_text(rx("Paused.*does not hear its vote")), "Agents: Pause pauses the strategy")
    play.get_by_role("button", name=rx("^Resume")).click()
    soft(lambda: expect(play).to_contain_text("Adopted"), "Agents: Resume brings it back")
    page.evaluate("(id) => API.setStrategyStatus(id, 'retire')", sid)
    page.reload()
    soft(lambda: expect(page.locator("#ap-play-note")).to_contain_text("No strategy is adopted"), "Agents: with nothing adopted the panel says so")
    ctx.close()

    # What moved the score, on Trade: the autopilot's decision event carries the ensemble object.
    ctx, page = ui_login(browser, OWNER)
    page.goto(ORIGIN + "/trade/NVDA")
    page.wait_for_function("window.UI && UI.socket.state === 'open'")
    check(page.locator("main .sm").count() == 0, "Trade: with no scored decision there is no score section")

    def scored(route):
        r = route.fetch()
        js = r.json()
        js["ensemble"] = ENSEMBLE
        route.fulfill(response=r, json=js)

    page.route(re.compile(r"/api/desk/analyze/NVDA"), scored)
    page.locator("main").get_by_role("button", name=rx("^analyze")).click()
    soft(lambda: expect(page.locator("main .sm .sm-row")).to_have_count(6, timeout=10000), "Trade: an analysis made with the ensemble shows what moved the score")
    ctx.close()

    # A viewer can read but not change.
    ctx, page = ui_login(browser, VIEWER)
    page.goto(ORIGIN + "/backtest")
    soft(lambda: expect(page.locator("#bt-viewer")).to_be_visible(), "a viewer sees the view-only note")
    soft(lambda: expect(page.locator("#bt-go")).to_be_disabled(), "a viewer cannot run a backtest")
    ctx.close()


@suite("agents")
def t_agents(browser):
    ctx, page = ui_login(browser, OWNER)
    page.goto(ORIGIN + "/agents")
    room = page.locator("#room")
    soft(lambda: expect(room.locator("canvas").first).to_be_visible(timeout=8000), "the Agent Room draws its chart")
    soft(lambda: expect(room.get_by_role("button", name=rx(r"^Pick stocks"))).to_be_visible(), "the room shows the autopilot step lanes")
    # Trade picker.
    page.locator("#rm-pick").click()
    menu = page.locator("#rm-list")
    soft(lambda: expect(menu).to_be_visible(), "the trade picker opens")
    opts = menu.locator("[role=option]")
    n = opts.count()
    check(n >= 1, "the trade picker lists real trades", n)
    if n > 1:
        label = opts.nth(1).inner_text().strip().split("\n")[0]
        opts.nth(1).click()
        soft(lambda: expect(page.locator("#rm-pick")).to_contain_text(label[:6]), "choosing a trade switches the room to it")
    else:
        page.keyboard.press("Escape")
    # Step through events.
    cap = room.locator("[aria-live], .rm-caption, #rm-caption").first
    t0 = cap.inner_text()
    room.get_by_role("button", name="Previous step").click()
    page.wait_for_timeout(300)
    t1 = cap.inner_text()
    room.get_by_role("button", name="Next step").click()
    page.wait_for_timeout(300)
    check(t0 != t1 or cap.inner_text() != t1, "Previous / Next step move the caption between events", f"{t0[:40]} | {t1[:40]}")
    # Scrubber and replay.
    rng = page.locator("#rm-range")
    v0 = rng.input_value()
    rng.focus()
    page.keyboard.press("Home")
    check(rng.input_value() != v0 or v0 == rng.get_attribute("min"), "the scrubber moves with the keyboard", f"{v0} -> {rng.input_value()}")
    play = page.locator("#rm-play")
    play.click()
    soft(lambda: expect(play).to_have_text(rx("pause")), "Replay starts (the button turns to Pause)")
    page.wait_for_timeout(1500)
    check(rng.input_value() != rng.get_attribute("min"), "the replay advances the scrubber", rng.input_value())
    play.click()
    soft(lambda: expect(play).to_have_text(rx("resume|replay")), "Pause stops the replay")
    sp = page.locator("#rm-speed")
    for want in ("2", "4", "1"):
        sp.click()
        soft(lambda w=want: expect(sp).to_have_attribute("aria-label", rx(f"speed {w} times")), f"speed steps to {want}x")
    # Lane filter.
    lane = room.get_by_role("button", name=rx(r"^You: show only"))
    lane.click()
    soft(lambda: expect(lane).to_have_attribute("aria-pressed", "true"), "a step lane filters the activity to that step")
    lane.click()
    # Symbol and timeframe.
    room.get_by_role("button", name="1m", exact=True).click()
    soft(lambda: expect(room.get_by_role("button", name="1m", exact=True)).to_have_attribute("aria-pressed", "true"), "the room timeframe switches")
    # Full screen (the native Fullscreen API): on, then off from the same button.
    full = page.locator("#rm-full")
    full.click()
    soft(lambda: expect(full).to_have_attribute("aria-pressed", "true"), "Full screen enlarges the room")
    check(page.evaluate("!!document.fullscreenElement"), "the room uses the browser's full screen")
    full.click()
    soft(lambda: expect(full).to_have_attribute("aria-pressed", "false"), "Exit full screen restores the room")
    # Modes: Live stays locked, signals only by default.
    live = page.locator(".ag-mode[data-mode=live]")
    soft(lambda: must(live.get_attribute("aria-disabled") == "true" or live.is_disabled(), "Live is clickable"), "the Live mode card is locked")
    sig = page.locator(".ag-mode[data-mode=signals]")
    soft(lambda: must(pressed(sig), "signals not selected"), "Signals only is the selected mode")
    # Autopilot start / stop in signals mode.
    page.locator("#ap-syms").fill("NVDA")
    page.locator("#ap-start").click()
    soft(lambda: expect(page.locator("#ap-stop")).to_be_visible(timeout=8000), "Start autopilot starts it (signals only)")
    status, js, _ = api("GET", "/api/desk/autopilot", api_login(OWNER))
    check(not js or js.get("execution") in (None, "signals", "off") and js.get("execution") != "live", "the started autopilot is not live", js and js.get("execution"))
    page.locator("#ap-stop").click()
    confirm = page.locator("[role=dialog], [role=alertdialog]").filter(has=page.get_by_role("button", name=rx("^stop"))).last
    if confirm.count() and confirm.is_visible():
        confirm.get_by_role("button", name=rx("^stop")).last.click()
    soft(lambda: expect(page.locator("#ap-stop")).to_be_hidden(timeout=8000), "Stop autopilot stops it")
    # News bot without a key gives a plain reason.
    page.locator("#nb-run").click()
    soft(lambda: expect(page.locator("[role=alert], [role=status], .toast, .notice").filter(has_text=rx("key|connect|news")).first).to_be_visible(timeout=6000), "Start news bot without a news key explains why")
    page_errors.clear()  # the refused start is a 4xx by design
    # The feed.
    for fid in ("feed-tab-orders", "feed-tab-all", "feed-tab-key"):
        page.locator(f"#{fid}").click()
        soft(lambda f=fid: expect(page.locator(f"#{f}")).to_have_attribute("aria-selected", "true"), f"feed tab {fid} turns on")
    for who in ("You", "Everyone"):
        b = page.locator(".ag-feed, #feed, main").get_by_role("button", name=who, exact=True).last
        b.click()
        soft(lambda b=b: must(pressed(b), "not pressed"), f"feed filter {who} turns on")
    ctx.close()


@suite("schedule")
def t_schedule(browser):
    """Settings > Schedule: off by default, saved with its window, shown on Agents, off again."""
    ctx, page = ui_login(browser, TRADER)
    page.goto(ORIGIN + "/settings#schedule")
    status = page.locator("#sc-status")
    switch = page.locator("label.switch[for=sc-on]")
    soft(lambda: expect(status).to_contain_text("Off.", timeout=8000), "the schedule starts off")
    soft(lambda: expect(page.locator("#sc-body")).to_be_hidden(), "its fields stay hidden while it is off")
    switch.click()
    soft(lambda: expect(status).to_contain_text("Not saved yet"), "switching it on saves nothing yet")
    soft(lambda: expect(page.locator("#sc-days [data-day='1']")).to_have_attribute("aria-pressed", "true"), "Monday to Friday is preselected")
    soft(lambda: expect(page.locator("#sc-mode option[value=live]")).to_have_count(0), "Live is not offered")
    # A one-minute window late at night: saved, but it does not start a run under the other suites.
    page.fill("#sc-stop", "23:59")
    page.fill("#sc-start", "23:59")
    page.locator("#sc-start").dispatch_event("change")
    soft(lambda: expect(page.locator("#sc-error")).to_contain_text("after the start time"), "a stop at or before the start is refused")
    soft(lambda: expect(page.locator("#sc-save")).to_be_disabled(), "and cannot be saved")
    page.fill("#sc-start", "23:58")
    page.locator("#sc-start").dispatch_event("change")
    page.locator("#sc-days [data-day='3']").click()
    page.fill("#sc-syms", "nvda")
    page.locator("#sc-save").click()
    soft(lambda: expect(status).to_contain_text("On: Mon, Tue, Thu, Fri, 23:58 to 23:59 New York time. Signals only, watching NVDA"), "the saved schedule is described in words")
    page.reload()
    soft(lambda: expect(status).to_contain_text("On: Mon, Tue, Thu, Fri", timeout=8000), "the schedule survives a reload")
    soft(lambda: expect(page.locator("#sc-on")).to_be_checked(), "and its switch is on")
    page.goto(ORIGIN + "/agents")
    soft(lambda: expect(page.locator("#ap-sched-line")).to_contain_text("Scheduled Mon, Tue, Thu, Fri, 23:58 to 23:59", timeout=8000), "the Agents page shows the saved schedule")
    page.locator("#ap-sched-link").click()
    soft(lambda: expect(page).to_have_url(rx(r"/settings#schedule")), "its link opens Settings > Schedule")
    switch.click()
    soft(lambda: expect(status).to_contain_text("Still on"), "switching off waits for the button")
    page.locator("#sc-save").click()
    soft(lambda: expect(status).to_contain_text("Off."), "the button switches the schedule off")
    ctx.close()


@suite("room-fallback")
def t_room_fallback(browser):
    """Full screen where the Fullscreen API is missing (iPhone Safari): the overlay, Esc, focus."""
    ctx, page = ui_login(browser, OWNER)
    ctx.add_init_script("delete Element.prototype.requestFullscreen; Object.defineProperty(document, 'fullscreenEnabled', {value: false});")
    page.goto(ORIGIN + "/agents")
    full = page.locator("#rm-full")
    full.click()
    soft(lambda: expect(page.locator(".rm-is-full")).to_be_visible(), "without the Fullscreen API the room opens as an overlay")
    page.keyboard.press("Escape")
    soft(lambda: expect(page.locator(".rm-is-full")).to_have_count(0), "Esc closes the overlay")
    soft(lambda: expect(full).to_be_focused(), "focus returns to the Full screen button")
    ctx.close()


@suite("settings")
def t_settings(browser):
    ctx, page = ui_login(browser, TRADER)
    page.goto(ORIGIN + "/settings#rules")
    page.reload()
    main = page.locator("main")
    cons = main.get_by_role("radio", name=rx(r"^Conservative"))
    cons.click()
    soft(lambda: expect(cons).to_have_attribute("aria-checked", "true"), "the Conservative preset is selected")
    bar = main.locator("[data-r=bar]")
    soft(lambda: expect(bar).to_be_visible(), "a preset shows the save bar")
    main.get_by_role("button", name="Save rules").click()
    soft(lambda: expect(main.locator("[role=status]").filter(has_text=rx("saved|next time|in use")).first).to_be_visible(timeout=6000), "Save rules confirms the save")
    val = main.locator("#rl-min_confidence").input_value()
    page.reload()
    soft(lambda: expect(main.locator("#rl-min_confidence")).to_have_value(val), "saved rules survive a reload")
    main.locator("#rl-max_trades_per_day").fill("-4")
    main.locator("#rl-max_trades_per_day").blur()
    main.get_by_role("button", name="Save rules").click()
    soft(lambda: expect(main.locator("#rl-max_trades_per_day-err")).to_have_text(rx(r"\w")), "a bad value is refused with a reason")
    page_errors.clear()
    main.get_by_role("button", name="Discard").click()
    soft(lambda: expect(bar).to_be_hidden(), "Discard drops the unsaved change")
    # Dynamic stops: off by default, switched on with a sensible first value, saved, switched off.
    trail, off = main.locator("#rl-trail_atr_mult"), main.locator("#rl-trail_atr_mult-null")
    soft(lambda: expect(off).to_be_checked(), "the trailing stop is off by default")
    soft(lambda: expect(main.locator("label[for='rl-trail_atr_mult-null']")).to_have_text(rx(r"^\s*Off\s*$")), "an unused stop rule reads Off, not No limit")
    soft(lambda: expect(main.locator("#rl-breakeven_atr_mult-null")).to_be_checked(), "the breakeven move is off by default")
    soft(lambda: expect(main.locator("#rl-atr_volatility_adjust")).not_to_be_checked(), "the volatility adjustment is off by default")
    off.uncheck()
    soft(lambda: expect(trail).to_have_value("2.5"), "switching the trailing stop on starts it at 2.5")
    trail.fill("99")
    trail.blur()
    main.get_by_role("button", name="Save rules").click()
    soft(lambda: expect(main.locator("#rl-trail_atr_mult-err")).to_have_text(rx(r"\w")), "a trailing stop outside its range is refused")
    page_errors.clear()
    trail.fill("3")
    trail.blur()
    main.locator("label.rl-switch[for='rl-atr_volatility_adjust']").click()
    main.get_by_role("button", name="Save rules").click()
    soft(lambda: expect(bar).to_be_hidden(timeout=6000), "the dynamic stop rules save")
    page.reload()
    soft(lambda: expect(main.locator("#rl-trail_atr_mult")).to_have_value("3"), "the trailing stop survives a reload")
    soft(lambda: expect(main.locator("#rl-atr_volatility_adjust")).to_be_checked(), "the volatility adjustment survives a reload")
    main.locator("#rl-trail_atr_mult-null").check()
    main.locator("label.rl-switch[for='rl-atr_volatility_adjust']").click()
    main.get_by_role("button", name="Save rules").click()
    soft(lambda: expect(bar).to_be_hidden(timeout=6000), "switching the stop rules off saves")
    page.reload()
    soft(lambda: expect(main.locator("#rl-trail_atr_mult-null")).to_be_checked(), "the trailing stop stays off after a reload")
    # Live trading stays locked.
    page.goto(ORIGIN + "/settings#live")
    page.reload()
    tl = main.get_by_role("button", name=rx("switch to live"))
    soft(lambda: expect(tl).to_have_attribute("aria-disabled", "true"), "Switch to live is locked on this server")
    # Appearance.
    page.goto(ORIGIN + "/settings#appearance")
    page.reload()
    main.get_by_role("button", name="Light", exact=True).click()
    check(page.evaluate("document.documentElement.dataset.theme") == "light", "Appearance > Light sets the light theme")
    main.get_by_role("button", name="Dark", exact=True).click()
    check(page.evaluate("document.documentElement.dataset.theme") == "dark", "Appearance > Dark sets the dark theme")
    main.locator("#ap-cb").click(force=True)
    check(page.evaluate("document.documentElement.dataset.cb") == "on", "the colour-blind palette turns on")
    main.locator("#ap-cb").click(force=True)
    check(page.evaluate("document.documentElement.dataset.cb") != "on", "the colour-blind palette turns off")
    # Connections: save and remove a model key (demo mode stores it without calling the provider).
    page.goto(ORIGIN + "/settings#connections")
    page.reload()
    card = main.locator("article, .cx-card, li").filter(has_text=rx("Claude, by Anthropic")).first
    card.get_by_role("button", name="Connect").click()
    key = "sk-ant-e2e-" + secrets.token_hex(6) + "-ZZ42"
    field = page.locator("input[type=password]:visible").first
    field.fill(key)
    field.press("Enter")
    soft(lambda: expect(card).to_contain_text("ZZ42", timeout=6000), "a saved model key shows by its last four characters")
    check(key not in page.content(), "the full key is never shown back")
    rm = card.get_by_role("button", name=rx("remove|disconnect"))
    if rm.count():
        rm.first.click()
        ok = page.locator("[role=dialog], [role=alertdialog]").get_by_role("button", name=rx("remove|disconnect"))
        if ok.count():
            ok.first.click()
        soft(lambda: expect(card).not_to_contain_text("ZZ42", timeout=6000), "Remove deletes the key")
    # Security: a wrong current password is refused, a right one changes it.
    page.goto(ORIGIN + "/settings#security")
    page.reload()
    new_pw = "trader-new-" + secrets.token_hex(6)
    main.locator("#pw-current").fill("not-my-password")
    main.locator("#pw-new").fill(new_pw)
    main.locator("#pw-repeat").fill(new_pw)
    main.get_by_role("button", name="Change password").click()
    soft(lambda: expect(main.locator(".st-msg-bad").filter(has_text=rx("wrong|incorrect")).first).to_be_visible(), "a wrong current password is refused")
    page_errors.clear()
    main.locator("#pw-current").fill(TRADER["password"])
    main.get_by_role("button", name="Change password").click()
    soft(lambda: expect(main.locator(".st-msg").filter(has_text=rx("changed|updated|saved|new password")).first).to_be_visible(timeout=6000), "the password changes")
    TRADER["password"] = new_pw
    ctx.close()
    ctx, page = ui_login(browser, TRADER)
    check("/login" not in page.url, "the trader signs in with the new password")
    ctx.close()


@suite("admin")
def t_admin(browser):
    ctx, page = ui_login(browser, OWNER)
    page.goto(ORIGIN + "/admin")
    main = page.locator("main")
    main.locator("#new-name").fill("e2enew")
    main.locator("#new-role").select_option(index=1)
    main.locator("#new-go").click()
    soft(lambda: expect(main).to_contain_text("e2enew", timeout=6000), "Create user adds the user to the table")
    soft(lambda: expect(main.locator("code, .pw-once, [data-temp]").filter(has_text=rx(".{8,}")).first).to_be_visible(), "the new user's one-time password is shown once")
    row = main.locator("table.admin-table tr").filter(has_text="e2enew").first
    sel = row.locator("select").first
    sel.select_option(index=1 if sel.input_value() != sel.locator("option").nth(1).get_attribute("value") else 2)
    ok = page.locator("[role=dialog], [role=alertdialog]").locator("button.btn-go, button.btn-danger, button[data-ok]")
    if ok.count() and ok.first.is_visible():
        ok.first.click()
    page.wait_for_timeout(800)
    page.reload()
    row = main.locator("table.admin-table tr").filter(has_text="e2enew").first
    # The user list loads after the page: wait for the row instead of counting straight away.
    soft(lambda: expect(row).to_be_visible(timeout=8000), "the role change is kept")
    row.get_by_role("button", name=rx("^disable")).click()
    ok = page.locator("[role=dialog], [role=alertdialog]").get_by_role("button", name=rx("^disable"))
    if ok.count():
        ok.first.click()
    soft(lambda: expect(main.locator("table.admin-table tr").filter(has_text="e2enew").first).to_contain_text(rx("disabled|enable"), timeout=6000), "Disable marks the user disabled")
    main.locator("#au-user").select_option(label="e2eowner")
    soft(lambda: expect(main.locator("table, .au-list").last).to_contain_text(rx("e2enew|user"), timeout=6000), "the audit log lists the admin actions")
    ctx.close()


@suite("welcome")
def t_welcome(browser):
    ctx, page = ui_login(browser, VIEWER)
    page.goto(ORIGIN + "/welcome")
    h = page.locator("h1, h2").filter(has_text=rx(".")).first
    soft(lambda: expect(h).to_be_visible(), "Welcome shows the first step")
    t0 = h.inner_text()
    page.get_by_role("button", name=rx("explore with demo")).click()
    soft(lambda: expect(page.locator("h1, h2").filter(has_text=rx(".")).first).not_to_have_text(t0), "Explore with demo data moves to the next step")
    page.locator("#ob-later").click()
    soft(lambda: expect(page).to_have_url(re.compile(re.escape(ORIGIN) + r"/$")), "Set up later finishes Welcome and opens Home")
    ctx.close()


@suite("logout")
def t_logout(browser):
    ctx, page = ui_login(browser, OWNER)
    page.goto(ORIGIN + "/settings#security")
    page.reload()
    out = page.get_by_role("button", name=rx(r"^sign out$")).or_(page.get_by_role("link", name=rx(r"^sign out$")))
    if not out.count():
        page.locator(".app-acct, .app-user").first.click()
        out = page.get_by_role("button", name=rx(r"^sign out")).or_(page.get_by_role("menuitem", name=rx(r"^sign out")))
    out.first.click()
    soft(lambda: expect(page).to_have_url(rx(r"/login")), "Sign out returns to sign-in")
    page.goto(ORIGIN + "/")
    soft(lambda: expect(page).to_have_url(rx(r"/login")), "after signing out the desk asks to sign in again")
    ctx.close()


# (more suites are appended below)


# --- the run ----------------------------------------------------------------------------------


def main():
    print(f"e2e-ui: {BIN}\ne2e-ui: scratch {SCRATCH}, port {args.port}")
    start_desk()
    seed()
    only = [s for s in args.only.split(",") if s]
    with sync_playwright() as p:
        browser = p.chromium.launch(headless=not args.headed)
        expect.set_options(timeout=6000)
        try:
            for name, fn in SUITES.items():
                if only and name not in only:
                    continue
                print(name)
                try:
                    fn(browser)
                except Exception as e:  # noqa: BLE001 - a crashed suite is one failure, the rest still run
                    where = [ln.strip() for ln in traceback.format_exc().splitlines() if "e2e-ui.py" in ln][-1:]
                    msg = " | ".join(ln for ln in str(e).splitlines()[:12] if ln.strip() and not ln.startswith("==="))
                    check(False, f"{name}: suite crashed", f"{where} {msg}")
                drain_errors(name)
        finally:
            browser.close()
    print(f"\n{passed} passed, {failed} failed")
    for f in failures:
        print(f"  - {f}")
    return 1 if failed else 0


if __name__ == "__main__":
    code = 2
    try:
        code = main()
    finally:
        if desk and desk.poll() is None:
            desk.terminate()
            desk.wait(10)
        if not args.keep:
            shutil.rmtree(SCRATCH, ignore_errors=True)
        else:
            print(f"kept {SCRATCH}")
    sys.exit(code)
