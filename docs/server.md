# Server

The server is one program, `netbooty-server`, usually run as one Docker
container. It does four things:

- answers boot apps and agents on **UDP 47000**, signing every answer;
- serves the **web page and JSON API** on **TCP 8470**;
- **pings** each PC to show whether it is on;
- sends **Wake-on-LAN** packets.

Put it on a machine that is always on and give that machine a fixed address
(a DHCP reservation is enough).

## Install with Docker

```bash
git clone https://github.com/3ig/net-booty-with-a-twist
cd net-booty-with-a-twist/server
cp .env.example .env            # set NETBOOTY_PASSWORD
docker compose up -d --build
```

The first start builds the image (a few minutes) and creates the server's
signing key. Then open `http://<server>:8470`.

To update: `git pull`, then `docker compose up -d --build` again. The key and
the list of PCs live in two Docker volumes and are kept.

### Why host networking

`compose.yaml` uses `network_mode: host`, and it has to:

- PCs find the server by UDP broadcast, which Docker's port publishing does
  not forward;
- Wake-on-LAN packets must reach the LAN;
- the server reads PCs' MAC addresses from the host's ARP table.

The server logs a warning if it finds itself on a Docker bridge network.

The container starts as root only to open the raw socket it pings with and to
take ownership of its data. It then continues as an unprivileged user
(`10001:10000`).

## Settings

Set these in `server/.env` (or as environment variables):

| Variable | Default | Meaning |
|---|---|---|
| `NETBOOTY_PASSWORD` | none, required by `compose.yaml` | The login password for the web page |
| `NETBOOTY_API_TOKEN` | none | Bearer token for the [API](api.md). Without it the API accepts only a login session |
| `NETBOOTY_PORT` | `47000` | UDP port for boot apps and agents |
| `NETBOOTY_WEB_PORT` | `8470` | TCP port of the web page |
| `NETBOOTY_WEB_BIND` | `0.0.0.0` | Address the web page listens on |
| `NETBOOTY_PING_SECS` | `15` | How often each PC is pinged |
| `NETBOOTY_WOL_ADDR` | `255.255.255.255` | Where Wake-on-LAN packets go: an address, optionally with `:port`. Set your subnet's broadcast address (e.g. `192.168.1.255`) if the default does not reach your PCs |
| `NETBOOTY_ADVERTISE_IP` | detected | The server address put into the pairing code, so PCs can also ask it directly. Set it if the wrong interface is picked; `none` leaves it out |

`NETBOOTY_WEB_BIND`, `NETBOOTY_WOL_ADDR` and `NETBOOTY_ADVERTISE_IP` are not
passed through by the shipped `compose.yaml`; add them under `environment:`
there if you need them.

## Without Docker

```bash
cargo build --release -p netbooty-server
sudo NETBOOTY_PASSWORD=… NETBOOTY_USER=<uid>:<gid> \
  ./target/release/netbooty-server --data /var/lib/netbooty serve
```

Started as root with `NETBOOTY_USER` set, it opens the ping socket and then
drops to that user. Started as a normal user it still works, but power status
needs permission to ping (the page says *Power status unavailable* otherwise).

## The web page

**PCs** tab: one card per PC.

- The icon and the line under the name show the state: *On*, *Off*,
  *Waking…*, *Restarting…*, *Turning off…*, and what the PC runs. "probably"
  means a guess from what the PC was told at boot; without that word the PC's
  agent reported it.
- **Wake** appears when the PC is off and its MAC address is known.
- **Restart** and **Off** appear when the PC's agent is connected.
- **One button per OS** appears for PCs with the boot app. What a tap does
  depends on the PC's state:

  | The PC is | A tap on an OS |
  |---|---|
  | off | wakes it into that OS |
  | on, with an agent | restarts it into that OS (after a confirmation) |
  | on, without an agent | stores the choice for its next restart |

- The **sliders icon** opens the PC's settings: what it boots by default,
  a one-time choice for the next boot, its name, boot targets, MAC and IP
  address, its agent, and removing it.

*Boots by default* can be one of the PC's targets or **last booted**: the OS
the boot app started last time.

**Add PC** adds a machine by its MAC address, for Wake-on-LAN only.

**Pair** tab: the pairing command for PCs with the boot app or the agent, the
server's key fingerprint, and the list of new PCs waiting for approval. When a
new request comes from a PC you already added by MAC address, the page offers
to add it to that PC instead of creating a second one.

## Command line

Everything the page does to boot choices also works from the shell:

```bash
docker compose exec netbooty netbooty-server status
```

| Command | Does |
|---|---|
| `status` | PCs, requests and what each was last told |
| `pair` | Prints the pairing code |
| `client list` | Approved PCs and pending requests |
| `client approve <id\|hostname> --name <name>` | Approves a pending request |
| `client add <id> --name <name>` | Approves a PC by ID without a request |
| `client rm <pc>` / `client dismiss <request>` | Removes a PC / drops a request |
| `set <pc> <target\|last\|none>` | What the PC boots by default (`none`: its own default) |
| `next <pc> <target\|last>` | What it boots on the next boot only |
| `restart <pc>` / `off <pc>` | Tells the PC's agent to restart or power off |
| `keygen --next` / `keygen --promote` | Key rotation, see below |

## Key rotation

To replace the server's signing key without losing your PCs:

1. `docker compose exec netbooty netbooty-server keygen --next`
2. Pair each PC again with the new code. It lists both keys, so PCs accept
   answers signed by either.
3. `docker compose exec netbooty netbooty-server keygen --promote`

## Backup

Two volumes hold everything: `netbooty-key` (the private key) and
`netbooty-state` (PCs, choices, agent keys). If you lose the key, every boot
app and agent has to be paired again.

## Security notes

- The page is plain HTTP, protected by one password. Keep the port on your own
  network, or put a reverse proxy with TLS in front of it.
- The private key is readable only by the server's user. Since the web page is
  part of the same program, a flaw in the web part could expose the key. That
  is one more reason not to expose the port to the internet.
- Unapproved PCs get no answer at all.
