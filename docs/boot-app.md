# Boot app

The boot app is a small UEFI program that the firmware starts before any OS.
On every boot it asks the server which OS to start, shows a short menu, and
starts the chosen OS. You need it only on PCs with more than one OS.

It comes from [upstream NetBooty](https://github.com/asszackwards/netbooty);
this fork adds [direct start](#direct-start).

> **It changes how the PC boots.** The installer is careful: it never removes
> other boot entries, and it lets you try the boot app once before making it
> the default. Still, know your firmware's boot menu key (often F12, F11 or
> Esc at power-on) before you start. See [Recovery](#recovery).

## Requirements

- A UEFI system. Any OS with a UEFI boot entry can be a target, on one or
  more disks.
- One Linux install on the PC, with systemd, to install and configure from.
- `efibootmgr`, `openssl`, `lsblk`; with Secure Boot also `sbsign` and
  `mokutil`. `scripts/bootstrap.sh` names the packages for your distro.
- The firmware's network stack enabled in its setup (often *Network Stack* or
  *UEFI Network Stack*; PXE itself can stay off).

## Install

```bash
git clone https://github.com/3ig/net-booty-with-a-twist && cd net-booty-with-a-twist
scripts/bootstrap.sh                      # checks tools, builds
sudo ./target/release/netbooty-setup      # interactive installer
```

The installer finds your OSes from the firmware's boot entries and asks which
to offer, their names and menu keys, the default, and how the menu behaves.
Preview it first, without changing anything:

```bash
./target/release/netbooty-setup setup --dry-run
```

Then it walks you through the rest. Run `sudo netbooty-setup` again at any
step:

1. **Secure Boot only:** it creates a signing key and queues it for shim
   (`mokutil` asks for a one-time password). Reboot; in the blue
   **MokManager** screen press a key within 10 seconds, choose
   *Enroll MOK → Continue → Yes*, enter the password, *Reboot*.
2. **Try it once.** The boot app is installed but not yet the default; the
   installer offers a one-time reboot into it. Your normal boot is untouched
   if anything is wrong.
3. **Activate.** Choose *Make NetBooty the default boot entry* (or run
   `sudo netbooty-setup activate`).

After installing, `netbooty-setup` lives in `/usr/local/sbin`, its settings in
`/etc/netbooty/netbooty.toml`.

## Pair with the server

Let the PC find the server:

```bash
sudo netbooty-setup pair --discover
```

or copy the command from the web page's **Pair** tab:

```bash
sudo netbooty-setup pair 'netbooty-pair:1:…'
```

Either way it shows the server's key fingerprint. **Check that it matches the
web page**: that check is what stops another machine on the network from
posing as your server. It then reinstalls the boot app with the server's key
and announces the PC. Approve it under *New PCs* on the **Pair** tab.

## The menu

↑/↓ move, Enter boots the highlighted entry, numbers and the shown letters
boot directly. *Automatic* (the first row, chosen when the countdown ends)
boots a pending OS request, otherwise the server's choice, otherwise the
default. The first key press restarts the countdown at 20 s; later keys do not
restart it again, so a stuck key or a forgotten menu cannot hold up the boot.

Order of precedence: **menu pick → OS request (`next`) → server → default.**

## The network step

The boot app uses the firmware's own network stack: DHCP, then a UDP broadcast
on port 47000, plus the server's address if it is known. This runs during the
menu countdown, so it normally adds no boot time. The menu shows its progress
on the *Network:* line.

Settings, passed to `sudo netbooty-setup install`:

| Option | Meaning |
|---|---|
| `--network off` | Do not ask a server |
| `--net-timeout <ms>` | How long to wait for an address (default 10000) |
| `--net-server <ip>` | The server's address, for networks where broadcast does not reach |
| `--net-port <port>` | The server's UDP port |

`sudo netbooty-setup doctor` shows the last result under *Last network*. See
[Troubleshooting](troubleshooting.md#the-boot-app-does-not-reach-the-server).

## How an OS is started

**By default: `BootNext` and a reset.** The boot app sets the firmware's
`BootNext` variable to the chosen OS's own boot entry and resets. The firmware
then starts that entry as if you had picked it yourself. Nothing is
chainloaded, so each OS's measured boot is exactly what it would be without
the boot app. BitLocker, for example, keeps working without asking for its
recovery key. The price is a second pass through the firmware's start-up.

### Direct start

A target can skip the reset. With `start=direct` in its target spec, the boot
app loads and starts that OS's loader itself, with the load options of the
OS's boot entry:

```bash
sudo netbooty-setup install \
  --target 'name=linux,path=/EFI/LIMINE/LIMINE_X64.EFI,start=direct' \
  --target 'name=windows,…'
```

Things to know:

- That OS sees the boot app's entry in `BootCurrent`, and its measured boot
  includes the boot app.
- For that reason `netbooty-setup` **refuses it for Windows Boot Manager**: a
  Windows with BitLocker would ask for its recovery key. Write `start=direct!`
  to insist, if BitLocker is off.
- If the loader cannot be loaded, or returns, the boot app falls back to
  `BootNext` and a reset.
- It has been tried on one PC (AMI firmware, Secure Boot off, Limine). There
  it saved about 9 seconds per boot. It has not been tried with Secure Boot.

## Last booted

*Last booted* as a boot choice means the OS the boot app started last time,
however it was chosen (menu pick, OS request, server or default). The boot app
keeps it in the PC's NVRAM (`NetBootyLast`, shown by `netbooty-setup doctor`).
OSes started by other means, such as the firmware's boot menu, do not count.
With nothing recorded yet, the PC boots its own default.

## Everyday commands on the PC

| From | Command |
|---|---|
| Linux | `sudo netbooty-setup next windows` boots *windows* once on the next boot (`next clear` cancels) |
| Linux | `sudo netbooty-setup announce` shows this PC to the paired server again for approval |
| Linux | `sudo netbooty-setup doctor` prints a read-only report of boot entries, targets, keys and services |
| Linux | `sudo netbooty-setup` lets you change settings, repair or uninstall |
| Windows | `tools\windows\netbooty.ps1 next linux` (elevated PowerShell) |

### Windows helper

`tools/windows/netbooty.ps1`, from an elevated PowerShell:

```powershell
Set-ExecutionPolicy -Scope Process Bypass
.\netbooty.ps1 status              # boot order and pending request
.\netbooty.ps1 next linux          # boot "linux" once on the next boot
.\netbooty.ps1 install-task        # keep NetBooty first after Windows Update
```

## Maintenance

OS updates can put their own boot entry first, and a distro shim update makes
the boot app's copy outdated. `netbooty-maintain.service` runs
`netbooty-setup maintain` at every boot and shutdown, and
`netbooty-refresh.path` runs it when the distro shim changes. It:

- moves NetBooty back to the front of the boot order,
- refreshes NetBooty's copy of shim and MokManager,
- reinstalls NetBooty if its boot entry or files disappeared,

and changes nothing when all is well. On Windows, `install-task` does the boot
order part at startup. The [agent](agent.md#keeping-the-boot-app-first) can do
the boot order part instead, with `--keep-first`.

## How it is installed (shim mode, Secure Boot)

```
\EFI\netbooty\shimx64.efi   copy of the distro's shim (Microsoft-signed)
\EFI\netbooty\mmx64.efi     copy of MokManager
\EFI\netbooty\grubx64.efi   NetBooty, signed with its own MOK
Boot#### "NetBooty"         -> \EFI\netbooty\shimx64.efi
```

The boot entry points at NetBooty's own copy of shim rather than the distro's
shim with an argument: some firmware (seen on AMI Aptio) treats entries with
the same file path as duplicates and deletes one of them.

Secure Boot also works with your own keys (e.g. sbctl), or off.

## Uninstall

```bash
sudo netbooty-setup uninstall
```

Removes the boot entry, the files on the ESP, the services, settings and the
installed tool. The signing key in `/var/lib/netbooty/keys` is kept; to also
remove it from shim: `sudo mokutil --delete /var/lib/netbooty/keys/netbooty.der`.

## Recovery

The boot app never removes other boot entries, and if it cannot boot its
choice it returns to the firmware, which continues with the next entry. If
something still goes wrong, use your firmware's boot menu (often F12, F11 or
Esc at power-on) to start an OS directly, then run `sudo netbooty-setup` to
repair or uninstall.
