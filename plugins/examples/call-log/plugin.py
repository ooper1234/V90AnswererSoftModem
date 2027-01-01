"""Something that happens when a call connects and ends."""
import json
import time
import urllib.request


def event(name, call, plugin):
    if name == "ended":
        what = f"{call.mode}, {call.tx}/{call.rx} bit/s" if call.mode else "did not connect"
        with open(plugin.data / "calls.txt", "a", encoding="utf-8") as log:
            log.write(f"{time.strftime('%F %T')}  {call.number or 'no number':<16} {call.seconds:>6} s  {what}\n")
    if plugin.settings.webhook:
        number = call.number or "Someone"
        if call.number and not plugin.settings.numbers:
            number = "..." + call.number[-2:]
        if name == "connected":
            post(plugin, f"{number} is connected: {call.mode}, {call.tx}/{call.rx} bit/s")
        elif call.mode:
            post(plugin, f"{number} has hung up after {call.seconds // 60} min {call.seconds % 60} s")


def post(plugin, text):
    request = urllib.request.Request(
        plugin.settings.webhook, json.dumps({"content": text}).encode(),
        {"Content-Type": "application/json", "User-Agent": "v90-plugin"})
    try:
        urllib.request.urlopen(request, timeout=20).close()
    except (OSError, ValueError) as e:
        plugin.log("Discord did not take it:", type(e).__name__)    # not the address: it is a secret


def page(name, plugin):
    log = plugin.data / "calls.txt"
    print("\n".join(log.read_text("utf-8").splitlines()[-20:]) if log.exists() else "No calls yet.")
