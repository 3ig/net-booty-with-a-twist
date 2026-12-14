# NetBooty with a twist

Turn the PCs on your network on and off, restart them, and choose which OS a
multi-boot PC starts, from one web page on your phone or desktop.

![The PCs page: one card per PC with its state, power buttons and one button per OS](docs/img/pcs-dark.jpg)

It is one small server (a Docker container) plus up to two optional parts on
each PC. You install only as much as you need:

| On the PC | The page can |
|---|---|
| **Nothing.** You add the PC by its MAC address | Wake it (Wake-on-LAN), show whether it is on |
| **+ the agent**, a small service in the OS (Linux, Windows) | Restart it, turn it off, show which OS is running |
| **+ the boot app**, a UEFI boot selector (multi-boot PCs) | Start a chosen OS: wake the PC into it, or restart into it |

So it works as a plain Wake-on-LAN panel for a NAS or a single-OS desktop, and
as a remote OS switch for a PC that has Linux and Windows side by side.

> **This is a fork of [NetBooty](https://github.com/asszackwards/netbooty) by
> Zack Lassman.** The UEFI boot app, the signed network protocol, the installer
> and the boot server all come from that project. See
> [what this fork adds](#what-this-fork-adds) and [Credits](#credits).

## How it works

```
   phone / browser                      your PC
        |                     .-----------------------------.
        | web page, JSON API  |  boot app (UEFI, optional)  |
        v                     |    asks at every boot:      |
 .---------------.  UDP 47000 |    "which OS do I start?"   |
 | NetBooty      |<-----------|                             |
 | server        |----------->|  agent (in the OS, optional)|
 | (one Docker   |  signed    |    reports the running OS,  |
 |  container)   |  answers   |    restarts / powers off    |
 '---------------'            '-----------------------------'
        |  Wake-on-LAN packet, ping
        '------------------------------------> network card
```

- The **server** keeps what each PC should boot, pings the PCs, sends
  Wake-on-LAN packets and serves the web page and a JSON API.
- The **boot app** runs before any OS. It asks the server which OS to start,
  then starts it. If the server does not answer, it boots the PC's default.
- The **agent** runs inside an OS. It only talks *to* the server, so the PC
  needs no open port.
- The boot app and the agent act only on answers signed with the server's
  key, which they learn when you pair them. Another machine on the network
  cannot restart your PC or change what it boots.

More in [How it works](docs/how-it-works.md).

## Quick start

### 1. Start the server

On a machine that is always on (a home server, a NAS, a Raspberry Pi), with
Docker:

```bash
git clone https://github.com/3ig/net-booty-with-a-twist
cd net-booty-with-a-twist/server
cp .env.example .env            # set NETBOOTY_PASSWORD
docker compose up -d --build
```

Open `http://<server>:8470` and log in. Details, settings and the command line
are in [Server](docs/server.md).

### 2. Add a PC to wake

On the page choose **Add PC** and enter a name and the PC's MAC address. That
is all Wake-on-LAN needs: the PC gets a **Wake** button and an on/off status.
Wake-on-LAN must be enabled in the PC's BIOS; see
[Troubleshooting](docs/troubleshooting.md#the-pc-does-not-wake).

### 3. Add the agent, for Restart and Off

Open the PC's settings on the page (the sliders icon) and copy the install
command shown under *Agent*. On the PC:

```bash
git clone https://github.com/3ig/net-booty-with-a-twist && cd net-booty-with-a-twist
cargo build --release -p netbooty-agent      # needs Rust: https://rustup.rs
sudo ./target/release/netbooty-agent install 'netbooty-pair:1:…' --id <PC id>
```

The page now shows which OS the PC runs, and **Restart** and **Off** buttons.
Windows, multi-boot PCs and uninstalling are covered in
[Agent](docs/agent.md).

### 4. Add the boot app, to choose the OS

On a PC with more than one OS, from one of its Linux installs:

```bash
scripts/bootstrap.sh                      # checks tools, builds
sudo ./target/release/netbooty-setup      # interactive installer
sudo netbooty-setup pair --discover       # tie it to your server
```

Approve the PC on the page's **Pair** tab. Its card then has one button per
OS: tap one to wake the PC into that OS, or to restart into it. The installer
tries the boot app once before making it the default, and never removes your
existing boot entries. Read [Boot app](docs/boot-app.md) first; it changes how
the PC boots.

## Documentation

| Page | What is in it |
|---|---|
| [Server](docs/server.md) | Installing, settings, the web page, the command line, key rotation |
| [Agent](docs/agent.md) | Installing on Linux and Windows, multi-boot PCs, trust, uninstalling |
| [Boot app](docs/boot-app.md) | Installer, menu, network, direct start, Secure Boot, maintenance, recovery |
| [API](docs/api.md) | The JSON API, for scripts and home automation |
| [How it works](docs/how-it-works.md) | The parts, the protocol, what is trusted and why |
| [Troubleshooting](docs/troubleshooting.md) | Wake-on-LAN, power status, the network at boot, agents |
| [Development](docs/development.md) | Building, tests, layout of the code |

## What this fork adds

Compared with [upstream NetBooty](https://github.com/asszackwards/netbooty):

- **An agent** for Linux and Windows (`netbooty-agent`): restart, power off,
  and a reliable "which OS is running" instead of a guess.
- **PCs without the boot app.** Add any machine by its MAC address and use the
  page as a Wake-on-LAN panel. Every part on a PC is optional.
- **One "start this OS now" action** (`POST /api/pcs/<pc>/boot`): it wakes a PC
  that is off into the OS, restarts one that is on, and does nothing when the
  OS already runs.
- **Direct start.** A boot target can be started by the boot app itself
  (`start=direct`) instead of through `BootNext` and a second pass through the
  firmware. On the PC this was built for, that cut a start into Linux from
  about 41 s to about 32 s.
- **The server is one Rust program.** The web page and API, which upstream
  runs as a separate Python app, are built into `netbooty-server`. The image
  is about 11 MB.
- **A new web page**, made for phones as much as desktops, in light and dark.

The boot app's messages are unchanged, so a boot app installed from upstream
keeps working with this server. The agent's messages are new.

## Status

This fork is young. It runs on its author's PC, and that is the only hardware
it has been tried on:

- one desktop with AMI firmware, Secure Boot off, CachyOS (Limine) and
  Windows 11 on separate disks, with the agent in both;
- the server in Docker on Linux (x86-64).

Not tried here: Secure Boot with the agent's boot-order option or with direct
start, other firmware, ARM. Upstream's QEMU test suite has not been run
against the changes yet. Expect rough edges, keep your firmware's boot menu
key in mind ([Recovery](docs/boot-app.md#recovery)), and please report what
you find.

## Security in short

- The web page is plain HTTP with one password. Keep it on your own network,
  or put it behind a reverse proxy with TLS.
- Whoever can log in can turn your PCs off and choose what they boot.
- PCs act only on answers signed by the server's key, for their own ID and a
  fresh nonce. The key never leaves the server.
- The agent runs as root (Linux) or SYSTEM (Windows), because restarting and
  powering off need that. It can restart or power off the PC and, if you ask
  for it, put the boot app first in the boot order. It does nothing else.

See [How it works](docs/how-it-works.md#what-is-trusted).

## Credits

[NetBooty](https://github.com/asszackwards/netbooty) was created by Zack
Lassman. This fork builds on that work and would not exist without it. If you
only need the remote OS choice, upstream is the place to start.

## Licence

`MIT OR Apache-2.0`, as declared by upstream in `Cargo.toml`.
