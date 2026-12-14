# Troubleshooting

## The PC does not wake

Wake-on-LAN is a feature of the PC's network card and firmware; the server
only sends the packet.

- **BIOS:** enable *Wake on LAN* (also called *Power On By PCI-E* or *Resume
  by LAN*) and turn **ErP** (or *Deep Sleep*, *EuP*) **off**. With ErP on, the
  network card gets no power when the PC is off.
- **Check the link light** on the PC's network port while it is off. No light
  means the card is unpowered and cannot hear the packet.
- **Windows:** in Device Manager, on the network adapter's *Power Management*
  tab, allow the device to wake the computer; under *Advanced*, enable *Wake
  on Magic Packet*. Turn off *Fast Startup* (Control Panel → Power Options),
  which leaves many cards unable to wake after a shutdown.
- **Linux:** `sudo ethtool <interface> | grep Wake-on` should show `g`. If it
  shows `d`: `sudo ethtool -s <interface> wol g`, and make it permanent in
  your network manager.
- **Wi-Fi** generally cannot wake a PC that is off. Use a cable.
- **The MAC address** in the PC's settings must be the wired card's.
- **Other subnet or VLAN:** set `NETBOOTY_WOL_ADDR` on the server to the PCs'
  subnet broadcast address, e.g. `192.168.1.255`.
- After a **power cut** some PCs do not wake until they have been started by
  hand once.

## The page shows the PC as off, but it is on

The server decides by ping.

- **Windows does not answer ping by default.** In an elevated PowerShell:
  `Enable-NetFirewallRule -Name FPS-ICMP4-ERQ-In`
- **The address changed.** The server pings the address the PC last contacted
  it from. Enter a fixed IP address in the PC's settings, or give the PC a
  DHCP reservation.
- With an agent installed this matters less: a connected agent counts as on.

## "Power status unavailable"

The server could not open its ping socket. In Docker, the container was
started without the default capabilities; it needs `NET_RAW`. Outside Docker,
start the server as root with `NETBOOTY_USER` set (see
[Server](server.md#without-docker)).

## The boot app does not reach the server

On the PC, `sudo netbooty-setup doctor` shows the last attempt under *Last
network*, and the boot menu shows it on its *Network:* line.

- **`no network stack`:** the firmware's network stack is off. Enable *Network
  Stack* (or *UEFI Network Stack*) in the firmware setup; PXE can stay off.
  Some newer EDK2-based firmware also refuses to start networking without a
  random number generator.
- **No address in time.** Some network cards take longer to get a link after
  one OS than after another: on the PC this fork was built for, the firmware
  needed more than 5 s for DHCP after Windows had run. Give it more time:
  `sudo netbooty-setup install --net-timeout 15000`. The wait overlaps the
  menu countdown.
- **Broadcast does not reach the server** (VLANs, some Wi-Fi bridges): pair
  with a code that contains the server's address, or pass `--net-server <ip>`.
- **The server runs in Docker without host networking.** It must use
  `network_mode: host`.
- **The PC is not approved.** Look at the page's Pair tab.

When the server cannot be reached, the PC boots its default. Nothing breaks;
the choice just is not applied.

## Restart and Off are missing

Those buttons appear only while the PC's agent is connected.

- On the PC: `netbooty-agent status`, and `journalctl -u netbooty-agent` on
  Linux.
- **"A new agent answers for this PC":** press *Accept this agent* on the PC's
  card. This is expected after installing the agent in a second OS, or after
  reinstalling it.
- The agent needs to reach the server on UDP 47000. A firewall on the
  *server* must allow that port.

## The PC restarted into the wrong OS

- The agent in each OS must be installed with that OS's `--target` name, and
  the names must match the PC's boot targets on the page.
- Something else is first in the firmware's boot order, so the boot app did
  not run. `sudo netbooty-setup doctor` shows it; `sudo netbooty-setup` can
  repair it. See [keeping the boot app first](agent.md#keeping-the-boot-app-first).

## Windows asks for the BitLocker recovery key

This happens if Windows Boot Manager was set to `start=direct!`. Set the
target back to `start=reset` (the default). See
[Direct start](boot-app.md#direct-start).

## Getting back to a normal boot

Use the firmware's boot menu (often F12, F11 or Esc at power-on) and start
your OS directly. The boot app never removes other boot entries. See
[Recovery](boot-app.md#recovery).
