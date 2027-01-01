"""A program for callers, with settings, a file of its own and a menu page."""
import time


def entries(plugin):
    book = plugin.data / "book.txt"
    return book.read_text("utf-8").splitlines() if book.exists() else []


def caller(line, plugin):
    line.clear()
    line.print(plugin.settings.welcome, "\n")
    for entry in entries(plugin)[-plugin.settings.show:]:
        line.print(" ", entry)
    name = line.ask("\nYour name (Enter: go back): ", limit=20).strip()
    if not name:
        return
    text = line.ask("Your message: ", limit=60).strip()
    if text:
        with open(plugin.data / "book.txt", "a", encoding="utf-8") as book:
            book.write(f"{time.strftime('%Y-%m-%d')} {name}: {text}\n")
        line.print("\nThank you!")


def page(name, plugin):
    print("\n".join(entries(plugin)) or "Nobody has signed it yet.")
