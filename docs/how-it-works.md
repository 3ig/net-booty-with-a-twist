# How it works

## The parts

| Part | Runs | Job |
|---|---|---|
| `netbooty-server` | on an always-on machine, in Docker | Keeps what each PC should boot, answers PCs, serves the page and API, pings, sends Wake-on-LAN |
| Boot app (`netbooty.efi`) | on the PC, before any OS | Asks the server which OS to start and starts it |
| `netbooty-agent` | on the PC, inside each OS | Reports the running OS, restarts and powers off on request |
| `netbooty-setup` | on the PC, in Linux | Installs, configures and pairs the boot app |

Only the server is required. A PC with nothing installed can still be woken
and shown as on or off.

## What happens when you tap an OS

The server looks at the PC's state and picks the shortest way there:

**The PC is off.**

1. The server stores the OS as a *one-time choice* for that PC.
2. It sends a Wake-on-LAN packet to the PC's MAC address.
3. The PC powers on. The boot app gets an address by DHCP and asks the server.
4. The server answers with the stored choice, signed, and clears it.
5. The boot app starts that OS.

**The PC is on and its agent is connected.**

1. The server stores the one-time choice and queues a *restart* for the agent.
2. The agent's next message (within about 3 seconds) gets the restart as its
   answer. It restarts the PC.
3. From here it is steps 3 to 5 above.

**The PC is on without an agent.** The server only stores the choice. It is
used the next time the PC restarts.

A magic packet cannot carry the choice itself, because the network card
consumes it in hardware. That is why the choice is stored on the server first
and the PC asks for it.

## The protocol

Boot apps and agents talk to the server over UDP, port 47000 by default.

- The **boot app** sends a request with its client ID and a fresh random
  nonce: by broadcast, and directly to the server's address if it knows one.
  The server's answer names a target and is signed with the server's Ed25519
  key over the client ID and the nonce. The boot app checks the signature
  against the key it got at pairing, and ignores everything else.
- The **agent** sends a heartbeat every 3 seconds: its PC's ID, the OS it
  runs, and a signature made with the agent's own key. The answer is signed by
  the server and may carry one command, *restart* or *power off*. To keep an
  old captured heartbeat from being replayed, each answer carries a challenge
  that the next heartbeat has to echo.
- PCs that the server has not approved get no answer.

## Pairing

The pairing code (`netbooty-pair:1:<port>:<public key>:<address>`) holds the
server's public key and where to find the server. It contains no secret: it is
safe to copy around. What matters is that the PC gets the *right* key, which
is why the installers show the key's fingerprint and ask you to compare it
with the one on the web page.

## What is trusted

| Who | Can do | Cannot do |
|---|---|---|
| Someone who can log in to the page, or has the API token | Everything the page offers: wake, restart, power off, choose the OS, add and remove PCs | Run commands on a PC |
| Another machine on your network | Send Wake-on-LAN packets (anyone on a LAN can); make a boot app fall back to its default by getting in the way | Choose what a PC boots, restart it or turn it off |
| The server | Tell agents to restart or power off; tell boot apps which of their own targets to start | Start anything that is not one of the PC's configured targets; run commands on a PC |
| An agent | Report its OS; carry out restart and power off | Decide what the PC boots |

The server's private key is the root of this. It stays on the server, readable
only by the server's user.

## Power status

Every 15 seconds the server pings each PC at the address it last saw it at
(or the address you entered). From that and from what it knows it derives:

- **On** / **Off**, with the time since the change;
- **what the PC runs**: reported by the agent if there is one; otherwise what
  the server told the boot app at this power-on ("probably"); plus a hint from
  the ping's TTL (Windows answers with 128, Linux with 64);
- **Waking…**, **Restarting…**, **Turning off…** while an action it started is
  under way. If a woken PC does not come up within 3 minutes, the card says
  that it did not wake.

The server learns a PC's MAC address from the ARP table the first time it sees
the PC on, so a PC paired through the boot app or the agent usually needs no
MAC entered by hand.

## Where things are stored

On the server, under `/data` (two Docker volumes):

- `key/`: the signing key.
- `state/state.json`: PCs, their choices and agent keys. Written by the page,
  the API and the command line.
- `state/status.json`, `requests.json`, `public.json`: what the responder
  last saw, pending pairing requests, and the public key and pairing code.

On a PC: the boot app and its settings on the EFI system partition and in
`/etc/netbooty/netbooty.toml`; the agent's settings and key in
`/etc/netbooty/agent.toml` or `C:\ProgramData\NetBooty\agent.toml`.
