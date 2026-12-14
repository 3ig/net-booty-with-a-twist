# API

Everything the web page does goes through a small JSON API on the web port
(8470). Use it from scripts, a phone shortcut or home automation.

## Authentication

Set `NETBOOTY_API_TOKEN` on the server and send it as a bearer token:

```bash
export TOKEN=…            # the value of NETBOOTY_API_TOKEN
export URL=http://server:8470

curl -H "Authorization: Bearer $TOKEN" $URL/api/state
```

A browser login session is accepted as well. Without either, the answer is
`401`. Requests with a body send JSON; the examples below use `curl -d`.

A PC is addressed by its **name** (case does not matter) or its full **ID**.

## Answers

| Status | Meaning |
|---|---|
| `200` | Done. The body is JSON, at least `{"ok": true}` |
| `400` | The request is wrong, or there is no PC of that name: `{"error": "…"}` says why |
| `401` | Not authenticated |
| `404` | No such route |
| `409` | The PC cannot do that right now, e.g. Restart without a connected agent |

## Start an OS

The one call for "I want this PC running this OS":

```bash
curl -H "Authorization: Bearer $TOKEN" -d '{"target":"windows"}' $URL/api/pcs/gamingpc/boot
```

```json
{"ok": true, "result": "waking", "message": "Waking gamingpc into windows"}
```

| `result` | What happened |
|---|---|
| `waking` | The PC was off: the choice is stored for one boot and a Wake-on-LAN packet sent |
| `restarting` | The PC is on with an agent: it restarts into the target |
| `already` | The agent reports that the target is running: nothing to do |
| `pending` | The PC is on without an agent: the choice waits for its next restart |

It needs the boot app on the PC (`409` otherwise).

## Power

```bash
curl -H "Authorization: Bearer $TOKEN" -d '{}' $URL/api/pcs/nas/wake
curl -H "Authorization: Bearer $TOKEN" -d '{}' $URL/api/pcs/gamingpc/restart
curl -H "Authorization: Bearer $TOKEN" -d '{}' $URL/api/pcs/gamingpc/off
```

- `wake` sends a Wake-on-LAN packet; it needs the PC's MAC address. An
  optional `"target"` stores a one-time boot choice first.
- `restart` and `off` need a connected agent (`409` without). `restart` brings
  the PC back in the OS it is running.

## Boot choice

```bash
# what the PC boots by default: a target, or "@last" for "last booted"
curl -H "Authorization: Bearer $TOKEN" -d '{"target":"linux"}'  $URL/api/pcs/gamingpc/choice
# what it boots on the next boot only; null cancels
curl -H "Authorization: Bearer $TOKEN" -d '{"target":"windows"}' $URL/api/pcs/gamingpc/once
curl -H "Authorization: Bearer $TOKEN" -d '{"target":null}'      $URL/api/pcs/gamingpc/once
```

## State

`GET /api/state` returns everything the page shows:

```json
{
  "now": 1797263088,
  "pcs": [
    {
      "id": "0123456789abcdef0123456789abcdef",
      "name": "gamingpc",
      "targets": ["linux", "windows"],
      "choice": "linux",
      "once": null,
      "mac": "aa:bb:cc:dd:ee:ff",
      "ip": null,
      "from": "192.168.1.20",
      "last_seen": 1797262000,
      "last_answer": "linux",
      "command": null,
      "power": {
        "state": "on",
        "since": 1797262010,
        "running": "linux",
        "reported": true,
        "os": "Fedora Linux 43",
        "os_hint": "Linux",
        "summary": "● On · running linux (Fedora Linux 43)"
      },
      "agent": {"online": true, "os": "Fedora Linux 43", "target": "linux", "keys": 2, "new_key": null},
      "abilities": {"wake": true, "boot_app": true, "agent": true}
    }
  ],
  "requests": [],
  "pairing": {"code": "netbooty-pair:1:…", "fingerprints": ["0000-0000-0000-0000"]}
}
```

The useful fields:

| Field | Meaning |
|---|---|
| `power.state` | `on`, `off`, `waking`, `restarting`, `stopping`, `unknown`, `unavailable` |
| `power.running` | The boot target it runs. `reported: true` means its agent said so; otherwise it is a guess from what the PC was told at boot |
| `power.summary` | One line of text, for showing as is |
| `abilities` | What works for this PC now: `wake` (MAC known), `boot_app` (it has targets), `agent` (its agent is connected) |
| `choice`, `once` | The default and the one-time boot choice. `@last` means "last booted" |
| `command` | A restart or power-off that the agent has not carried out yet |
| `requests` | PCs waiting for approval |

Times are Unix seconds. Fields may be added in later versions.

## Managing PCs

```bash
# add a PC by MAC address (Wake-on-LAN only); answers {"ok":true,"id":"…"}
curl -H "Authorization: Bearer $TOKEN" -d '{"name":"nas","mac":"aa:bb:cc:dd:ee:ff"}' $URL/api/pcs
# rename it, change its boot targets
curl -H "Authorization: Bearer $TOKEN" -d '{"name":"bigrig","targets":["windows","linux"]}' $URL/api/pcs/gamingpc
# set or clear (null) its MAC or IP address
curl -H "Authorization: Bearer $TOKEN" -d '{"mac":"aa:bb:cc:dd:ee:ff"}' $URL/api/pcs/gamingpc/mac
curl -H "Authorization: Bearer $TOKEN" -d '{"ip":"192.168.1.20"}'       $URL/api/pcs/gamingpc/ip
# remove it
curl -H "Authorization: Bearer $TOKEN" -X DELETE $URL/api/pcs/gamingpc
```

| Route | Body | Does |
|---|---|---|
| `POST /api/pcs` | `name`, `mac`, optional `ip` | Adds a wake-only PC |
| `POST /api/pcs/<pc>` | `name`, `targets` | Renames, sets targets |
| `DELETE /api/pcs/<pc>` | | Removes the PC |
| `POST /api/pcs/<pc>/mac`, `/ip` | `mac` / `ip`, or `null` | Sets or clears the address |
| `POST /api/pcs/<pc>/agent/accept` | optional `key` | Trusts the new agent that is waiting |
| `POST /api/pcs/<pc>/agent/forget` | | Drops all of the PC's agent keys |
| `POST /api/requests/<id>/approve` | `name`, optional `targets`, optional `merge` (an existing PC) | Approves a new PC, or adds it to an existing one |
| `POST /api/requests/<id>/dismiss` | | Drops the request |

Two more routes need no JSON: `GET /healthz` answers `ok` without
authentication, and `GET /pairing.txt` returns the pairing code to a logged-in
browser.

## Example: a shell function

```bash
boot() {   # boot <pc> <os>
  curl -fsS -H "Authorization: Bearer $TOKEN" -d "{\"target\":\"$2\"}" \
    "$URL/api/pcs/$1/boot" | sed 's/.*"message":"\([^"]*\)".*/\1\n/'
}
boot gamingpc windows
```
