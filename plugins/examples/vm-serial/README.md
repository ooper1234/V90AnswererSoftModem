# Callers on a virtual machine's serial port

Real modems dial your number, and a virtual machine (or DOSBox) gets them on
its COM port: a Windows Server 2003 dial-up server, or a DOS BBS.

```
real modem --phone line--> this server --TCP--> the VM's COM port
```

```sh
./setup.sh plugin add plugins/examples/vm-serial
./setup.sh plugin set vm-serial address 192.168.1.60:5000
```

## Settings

| Setting | |
|---|---|
| `address` | Where the VM's serial port is. `192.168.1.60:5000`: this server connects to it. `:5000`: the VM connects to this server |
| `modem` | `y`: the VM finds a modem on its COM port (`AT` commands, `RING`, `CONNECT 50666`). For Windows RAS and most BBS programs. `n`: the bare connection, for DOSBox's own modem or a null modem cable |
| `calls` | `menu`: callers choose the VM from the menu. `all`: every call goes to the VM at once, and this server's own PPP is not used |

The connection has no password and no encryption: keep the port on your own
network, and closed to the internet.

## The serial port

- **QEMU:** `-serial tcp:0.0.0.0:5000,server=on,wait=off`
- **VirtualBox:** `VBoxManage modifyvm NAME --uart1 0x3F8 4 --uartmode1 tcpserver 5000`
  (from 7.0 on, `--uart-mode1`). In the window: Serial Ports, Port Mode *TCP*,
  *Connect to existing pipe/socket* off, Path `5000`.
- **DOSBox:** in its configuration, `serial1=modem listenport:5000`, and
  `modem` set to `n`: DOSBox has a modem of its own, and it rings.

## Windows Server 2003

With `modem` on `y` and `calls` on `all`:

1. Control Panel, Phone and Modem Options, Modems, Add. Tick *Don't detect my
   modem*, choose *Standard 56000 bps Modem* and COM1. Maximum port speed
   115200.
2. Administrative Tools, Routing and Remote Access. Right-click the server,
   Configure and Enable, Custom configuration, *Dial-up access*.
3. Ports, Properties, the modem, Configure: tick *Remote access connections*.
4. In the user's properties, Dial-in: *Allow access*.

Callers log in with that Windows user.

## Good to know

- One COM port carries one call. A second caller finds it busy.
- A TCP connection has no Carrier Detect or DTR wires. The plugin says
  `NO CARRIER` when the caller hangs up, and the VM hangs up with `+++` and
  `ATH`. Software that looks only at the wires notices the end of a call late
  or not at all.
- It answers calls only; the VM cannot dial out.
- Tested with calls from a software modem into DOSBox 0.74 (its own modem, and the plugin's),
  and with a Linux dial-up server in QEMU, over its serial port: PPP login,
  files, and either side hanging up. Not yet with a real Windows Server 2003.
