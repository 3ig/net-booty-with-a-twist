# Agent

`netbooty-agent` is a small service that runs inside an OS, on Linux or
Windows. With it the server can:

- show **which OS the PC is running**, reported by the PC itself;
- **restart** the PC and **turn it off**;
- on multi-boot PCs, **restart into another OS** (together with the
  [boot app](boot-app.md)).

Every 3 seconds the agent sends a short message to the server (UDP 47000) and
reads the signed answer. It never listens for connections, so the PC needs no
open port and no firewall rule.

## Install on Linux

Needs systemd, and Rust to build ([rustup.rs](https://rustup.rs)).

```bash
git clone https://github.com/3ig/net-booty-with-a-twist && cd net-booty-with-a-twist
cargo build --release -p netbooty-agent
sudo ./target/release/netbooty-agent install 'netbooty-pair:1:…' --id <PC id>
```

Copy the exact command from the web page: open the PC's settings and look
under *Agent*. It contains the pairing code and the PC's ID.

The installer shows the server's key fingerprint and asks you to confirm it.
**Compare it with the fingerprint on the page's Pair tab.** It then copies
itself to `/usr/local/sbin/netbooty-agent`, writes `/etc/netbooty/agent.toml`
and starts `netbooty-agent.service`.

## Install on Windows

Build `netbooty-agent.exe`, either on Windows with Rust installed
(`cargo build --release -p netbooty-agent`) or on Linux:

```bash
rustup target add x86_64-pc-windows-gnu      # needs the mingw-w64 linker
cargo build --release -p netbooty-agent --target x86_64-pc-windows-gnu
```

Then, in an **administrator** prompt on the PC:

```powershell
.\netbooty-agent.exe install 'netbooty-pair:1:…' --id <PC id>
```

It copies itself to `C:\Program Files\NetBooty`, writes
`C:\ProgramData\NetBooty\agent.toml` (readable by SYSTEM and Administrators
only) and starts the `NetBootyAgent` service.

## Options of `install`

| Option | Meaning |
|---|---|
| `--id <PC id>` | The PC's ID on the server. Without it, the agent uses the boot app's ID if the boot app is installed in this OS, else it makes a new one and the PC shows up under *New PCs* for approval |
| `--target <name>` | Which boot target this OS is, e.g. `windows`. Only for PCs with the boot app |
| `--keep-first` | Keep the boot app first in the firmware's boot order (see below) |
| `--yes` | Do not ask to confirm the fingerprint |
| `--no-service` | Only write the settings; do not install or start the service |

Other commands: `netbooty-agent status` (settings, and whether the service
runs), `netbooty-agent run --dry-run` (run in the foreground and only log
restart and power-off commands), `netbooty-agent uninstall`.

## Multi-boot PCs

Install the agent **in each OS**, with that OS's target name:

```bash
sudo netbooty-agent install '…' --id <PC id> --target linux      # in Linux
.\netbooty-agent.exe install '…' --id <PC id> --target windows   # in Windows
```

The target name is how the server knows that "the PC runs *windows*", so it
must match the PC's boot target names on the page.

Each OS's agent has its own key. See the next section for what that means
when you install the second one.

## Which agents the server trusts

- The **first** agent that connects for a PC is trusted automatically, if it
  is connected at that moment.
- Any **later** one (the agent in the PC's other OS, or a reinstalled agent)
  waits. The PC's card shows *A new agent answers for this PC* with an
  **Accept this agent** button.
- **Forget agents**, in the PC's settings, drops all of a PC's agent keys.
  The next agent to connect is then treated as the first.

Accept a new agent only when you just installed one. A machine that knows a
PC's ID could otherwise pose as that PC's agent. It could then report a wrong
OS and swallow restart commands, but it could not make the real PC do
anything: PCs act only on what the server signs.

## Keeping the boot app first

Operating system updates sometimes put their own boot entry first, which
would bypass the boot app. With `--keep-first` the agent puts the boot app's
entry back to the front of the boot order when it starts and before it
restarts or powers off the PC. It moves entries only; it never creates or
deletes one.

Use it instead of the boot app's own maintenance service
(`netbooty-maintain`) and the Windows scheduled task, if you prefer to have
one service per OS rather than two.

## What the agent can do

The agent runs as root on Linux and as SYSTEM on Windows. It acts only on
answers signed by the server it was paired with, and the only things it does
are:

- `systemctl reboot` / `systemctl poweroff` on Linux, `shutdown /r` /
  `shutdown /s` on Windows;
- with `--keep-first`, reordering the firmware's boot order.

It does not run commands sent by the server, and it never decides what the PC
boots. To switch OS, the server stores a one-time choice and asks the agent
for a plain restart; the boot app then reads the choice.

## Uninstall

```bash
sudo netbooty-agent uninstall
```

```powershell
.\netbooty-agent.exe uninstall      # administrator prompt, with the file you installed from
```

This stops and removes the service and deletes the settings. Then use
*Forget agents* in the PC's settings on the page.
