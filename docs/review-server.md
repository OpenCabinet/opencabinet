<!--
SPDX-FileCopyrightText: 2026 OpenCabinet contributors
SPDX-License-Identifier: CC-BY-SA-4.0
-->

# Running a Review session server

OpenCabinet Review hosts live review sessions from the desktop of whoever
starts them, which works when everyone is on the same network. For people
in different offices, a **session server** holds the session instead
(RFC-0004 §7).

The server is `opencabinet-review-server`, licensed under the
**GNU Affero General Public License, version 3 or later**: if you run it
for other people, you must offer them its source code, including your
changes.

## Get it

Each release of OpenCabinet Review (tagged `review-v…`) carries it for
Linux (`.tar.gz`) and Windows (`.zip`), at Review's version,
with this guide, its license and, for Linux, a systemd service; check
the download against `SHA256SUMS.txt` in the same release
(`sha256sum -c --ignore-missing SHA256SUMS.txt`). Between releases, each
pull request that touches the server builds it: in the Actions tab, the
**Review server** run keeps it as an artifact for 30 days. You can also
build it from this repository:

```sh
cargo build --release -p opencabinet-review-server
```

## Start it

Run it on a machine people can reach, telling it the name or IPv4
address they reach it at:

```sh
opencabinet-review-server --address review.example.org --port 47100 --data /var/lib/opencabinet-review
```

| Option | Meaning | Default |
| --- | --- | --- |
| `--address` | Name or IPv4 address people reach the server at | (needed) |
| `--port` | TCP port to listen on | 47100 |
| `--data` | Folder for the server's certificate and keys | `./review-server` |
| `--bind` | IPv4 address to listen on, such as the machine's Tailscale address | `0.0.0.0` (every address) |
| `--max-connections` | Most connections at once | 64 |
| `--max-message-mb` | Largest drawing, or message, taken (at most 512) | 512 |
| `--max-memory-mb` | Most memory all rooms may take together | 1024 |
| `--open` | Let anyone who reaches the server start a session, without a key | off |

`opencabinet-review-server --version` says which version it is. It
prints the **server address**, such as
`ocs2:review.example.org:47100:3f2a…:9c41…`. The last part is the
server's **key for new sessions**: only who has the whole address can
start a session on the server. Give it only to the people who start
sessions, and treat it as a secret: keep it out of public chats,
issues and screenshots. Whoever joins needs just the invitation. With
`--open` the
address has no key (`ocs1:…`) and anyone who reaches the port can start
a session. Open the port in the machine's firewall.

When `--bind` names an address another service brings up, such as
Tailscale's, start the server after it: in the systemd service, add
`After=tailscaled.service` and `Wants=tailscaled.service` under
`[Unit]`.

### Limits

The server keeps what unknown people can make it do small. Until a
connection shows an invitation or the key, it may send only a short
first message, and must send it within 30 seconds; a connection past
`--max-connections` is closed at once. A new session is announced with
its size before it is sent: the server refuses it when it is larger
than `--max-message-mb` or when the rooms would take more than
`--max-memory-mb`. Review pings every 20 seconds; a member the server
has not heard from for 90 seconds is let go, so a room nobody is really
in empties and is dropped an hour later. At most 1000 rooms are kept.

Review, hosts and servers say which version of the session protocol
they speak; a different one is refused with a message saying which side
to update. Keep the server and Review at the same version.

### What it logs

One line a time: who connected and was refused and why, rooms started
(with their size), joined, left and closed, and, every minute when it
changed, how many rooms and connections there are and the memory rooms
take. Rooms are named by a short code that does not give their secret
away. Under systemd, `journalctl -u opencabinet-review-server` shows
them.

## Run it as a service on Linux

`packaging/linux/opencabinet-review-server.service` runs it with systemd
under a user of its own, its certificate kept in
`/var/lib/opencabinet-review-server`, and little else it may touch:

```sh
sudo cp opencabinet-review-server /usr/local/bin/
sudo cp opencabinet-review-server.service /etc/systemd/system/
sudo nano /etc/systemd/system/opencabinet-review-server.service   # your server's name
sudo systemctl daemon-reload
sudo systemctl enable --now opencabinet-review-server
journalctl -u opencabinet-review-server   # the server address
```

## Keep the data folder private

The data folder holds the server's certificate (`certificate.der`), its
private key (`key.der`) and its key for new sessions (`room.key`). They
are made the first time and kept, so the server address stays the same
between runs; the server writes the two keys readable only by its own
account. Whoever has the private key can pretend to be the server, and
whoever has `room.key` can start sessions: keep the folder readable only
by the account running the server, and keep backups of it as private.

## Change the certificate or the key

If the private key may have leaked, or the address went to people who
should no longer start sessions:

1. Stop the server, when nobody is in a session: stopping ends every
   room.
2. Delete `key.der` and `certificate.der` for a new certificate, or
   `room.key` for a new key for new sessions, or both.
3. Start the server and give everyone who starts sessions the new
   address it prints. The old address stops working.

## How a session on a server works

1. Someone opens a drawing in Review, opens the Session panel, pastes
   the server address and presses **Start**.
2. Review asks the server whether it will take a session of that size,
   with the key from the address. On its yes, Review sends the drawing
   and the session; the server makes a room and answers with its
   secret, and Review shows the invitation.
3. Everyone else joins with that invitation, as with a desktop host.

The connection is encrypted with TLS. Review checks that the server's
certificate is the one the address names, so no certificate authority is
needed. Only who has the invitation's secret gets into a room.

The server keeps rooms in memory only. A room nobody has been in for an
hour is dropped; restarting the server drops every room. Each person
keeps their own copy of the markups, and saving in Review writes them to
their PDF as usual.
