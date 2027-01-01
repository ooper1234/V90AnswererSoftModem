# Plugins

Put a plugin's `.zip` file in this folder. It is read as it is, without being
unpacked, from the next call on: no restart and no rebuild. Take it out, and it
is gone.

`./setup.sh`, then **P** (Plugins), shows what there is, turns plugins on and
off and changes their settings. The same as single commands:

```sh
./setup.sh plugin                        # what there is
./setup.sh plugin add ~/Downloads/x.zip  # checks it, then puts it here
./setup.sh plugin off guestbook          # and: on guestbook
./setup.sh plugin set guestbook welcome "Hi there"
./setup.sh plugin remove guestbook
```

**A plugin is a program that runs on your server.** It can read the server's
settings, hear the calls and use your network. Add only what you trust.

Four examples are in `examples/`. They do nothing until you add them
(**E** in the menu, or `./setup.sh plugin add plugins/examples/guestbook`):

| Example | Shows |
|---|---|
| [`guestbook`](examples/guestbook) | a program for callers, settings, a menu page |
| [`call-log`](examples/call-log) | something that happens with each call; can post to Discord |
| [`vm-serial`](examples/vm-serial) | callers put through to a virtual machine's or DOSBox's serial port |
| [`tone-modem`](examples/tone-modem) | a new kind of modem, in 150 lines |

## Making one

A plugin is two files, in a zip or (handy while you write it) in a folder here:

`plugin.json`

```json
{
  "api": 1,
  "name": "hello",
  "title": "Hello",
  "version": "1.0",
  "description": "says hello",
  "caller": true,
  "settings": [
    {"key": "greeting", "label": "What to say", "type": "text", "default": "Hello"}
  ]
}
```

`plugin.py`

```python
def caller(line, plugin):
    name = line.ask("Your name: ")
    line.print(plugin.settings.greeting, name)
    line.pause()
```

To make the zip: `cd hello && zip -r ../hello.zip .`

`name` is small letters, digits, `-` and `_`. Only Python's own modules are
there (Python 3.12); other `.py` files in the zip can be imported.

What a plugin prints, and its errors, are in `./setup.sh logs`; those of a
caller program are in `deploy/logs/pppd-callN.log`.

### What it can do

Say in `plugin.json` which of these `plugin.py` has:

| `plugin.json` | `plugin.py` | Runs |
|---|---|---|
| `"caller": true` | `caller(line, plugin)` | when a caller picks it from the menu |
| `"caller": {"first": true}` | also `first(call, plugin)` | before the menu and PPP: return `True`, and the call goes straight to `caller` |
| `"events": ["started", "connected", "ended"]` | `event(name, call, plugin)` | at those moments of every call, for a minute at most |
| `"modem": true` | `class Modem` | with the sound of every call |
| `"service": true` | `service(plugin)` | all the time, calls or none; started again if it ends |
| `"menu": [{"id": "x", "title": "..."}]` | `page(id, plugin)` | from setup.sh's menu; what it prints is shown |
| `"settings": [...]` | `plugin.settings.KEY` | |

Settings have a `key`, a `label`, a `default` and a `type`: `text`, `secret`
(hidden), `number`, `yesno`, or `choice` with `"choices": ["a", "b"]`.

**`plugin`** has `settings`, `data` (a folder to keep files in, on your
computer `deploy/plugin-data/NAME`), `log(text)`, `read("file")` for a file in
the zip, as bytes, and `file("file")` for the same as a path, for a program
that is to be run.

**`call`** has `number` (the caller's, or empty), `mode` ("V.34"...), `rx` and
`tx` (bit/s from and to the caller), and at the end `seconds`, `bytes_in` and
`bytes_out`.

### Programs for callers

With any of them on, a caller sees `Press Enter for the menu`. Whoever does
gets the menu (after logging in, if PPP asks for a login here). A computer
that starts PPP gets PPP at once, as without plugins; so does one that is
silent for 15 seconds.

| `line.` | |
|---|---|
| `print(...)` | text; `\n` is a new line, characters are the old PC's (cp437) |
| `ask("Name: ", hidden=False, limit=78)` | a line that the caller types |
| `key(timeout)` | one key, or `None` after so many seconds; Enter is `"\r"` |
| `pause()`, `clear()` | |
| `read(timeout)`, `write(data)` | bytes, as they are |
| `join(socket)` | puts the caller through to something else |
| `hang_up()` | |
| `call` | as above |

When the caller hangs up, the program is ended where it is.

### Modems

```python
class Modem:
    def __init__(self, call, plugin): ...
    def listen(self, samples): ...     # before: return True to take the call
    def audio(self, samples): ...      # after: return as many samples for the line
```

Sound comes 20 ms at a time: 160 numbers from -32768 to 32767, 8000 a second.
`listen` gets it while the server does not know yet what is calling, so there
may be gaps. Return `True` only when you are sure: the call is yours from then
on, and no other modem is tried. In `audio`:

- `call.connected("My modem", rx, tx)` once both ends understand each other:
  then PPP or the menu starts
- `call.received(data)`: bytes from the caller
- `call.to_send(n)`: up to n bytes to send
- `call.hang_up()`: the carrier has gone

There are 20 ms for each step. Plain Python manages a few hundred bit/s in
that; for more, put a compiled program in the zip and run it with
`plugin.file()`.
