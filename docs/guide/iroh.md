# iroh: Dial Nodes by Public Key

iroh gives each process a QUIC endpoint whose address is an ed25519 public
key: the **endpoint id**. A peer dials the id. The TLS handshake proves that
the remote end holds the key. With a relay, iroh also goes through NAT.

Autumn uses one iroh endpoint per process. The cluster
(`[cluster] transport = "iroh"`) can run on it, and the app can serve iroh
peers over it. Calling services over iroh (`iroh://` base URLs) comes later
(#3818).

Build with the `iroh` feature:

```toml
[dependencies]
autumn-web = { version = "...", features = ["iroh"] }
```

## Enable it

```toml
[iroh]
enabled = true
```

At boot the app logs its endpoint id and a dial address:

```text
INFO iroh endpoint bound endpoint_id=af06a3e3… dial_addr=af06a3e3…@10.0.0.4:51820
```

The endpoint id is public. Give it to the peers that dial this node.

### Configuration keys

| Key | Default | Meaning |
| --- | --- | --- |
| `enabled` | `false` | Bind the endpoint. |
| `secret_key_path` | `.autumn/iroh/secret.key` | The secret key: the node's identity. |
| `bind_addr` | `0.0.0.0:0` | The UDP `ip:port` to bind. Port `0` takes a free port. |
| `relay` | `"disabled"` | `"disabled"`, `"n0"` (n0's public relays) or `"custom"`. |
| `relay_urls` | `[]` | The relays for `relay = "custom"`. Each starts with `https://`. |
| `address_lookup` | `"static"` | `"static"` (from config and from connections) or `"n0-dns"`. |
| `allowed_peers` | `[]` | Endpoint ids that may connect. Empty means no list. |
| `allow_readable_secret_key` | `false` | Boot with a key file that group or others can access, and warn. |
| `allow_http_relay` | `false` | Accept `http://` relay URLs, for a local or test relay. |
| `serve_app` | `false` | Serve the app to iroh peers, as HTTP/3 on ALPN `h3`. |
| `serve_app_to_any_peer` | `false` | With `serve_app`, serve any peer, with no `allowed_peers` list. |

Each key has an `AUTUMN_IROH__<KEY>` env override. `relay_urls` and
`allowed_peers` take comma-separated values.

### The secret key

The app creates the key file on first boot, with mode `0600`, in a directory
with mode `0700`. The file holds 64 hex characters. A file with 32 raw bytes
is read too. On Unix, the app refuses to boot when group or others can
access the file. The app never logs the key.

A secret volume (for example, a Kubernetes Secret) can mount files with mode
`0644`. Set `defaultMode: 0600` on the volume. If you cannot, set
`allow_readable_secret_key = true`: the app then boots and logs a warning.

Keep the file across restarts: a new key is a new endpoint id. In a container,
put the file on a volume, or mount it from a secret store.

### Peer addresses

A peer address is one of:

- `<endpoint-id>`: dial by id. This needs an address from somewhere:
  `address_lookup = "n0-dns"`, or a connection that the peer opened. A relay
  is not a directory: it does not find a peer by its id.
- `<endpoint-id>@<ip:port>`: dial by id at a direct address. The handshake
  still checks the id.

The id is 64 lowercase hex characters. The address is an IP literal; host
names are not resolved.

## Defaults talk to no third party

`relay = "disabled"` and `address_lookup = "static"` are the defaults. The
endpoint then sends nothing to any server but its peers. Peers need a direct
address.

To go through NAT, set a relay. iroh uses the relay to coordinate hole
punching, and to carry traffic when a direct path fails. Traffic through a
relay stays end-to-end encrypted.

- `relay = "n0"` uses n0's public relays.
- `relay = "custom"` with `relay_urls` uses your own `iroh-relay` servers.

`address_lookup = "n0-dns"` publishes the endpoint's addresses to n0's
DNS, and resolves peers from it. Then a bare `<endpoint-id>` is enough to
dial.

## Who may connect

`allowed_peers` applies to every protocol that registers on the endpoint. A
peer not on the list completes the handshake, then the node closes the
connection. No protocol handler sees it. When you set the list, add the
cluster nodes too.

The endpoint asks a client to prove its address (a QUIC retry) when many
handshakes are in progress. A flood from spoofed addresses then holds no
handshake slot.

An unknown protocol (ALPN) fails the handshake.

## Serve the app over iroh

Browsers cannot dial iroh, so this does not replace the TCP or UDP
listeners. It is a second entry to the same app, for iroh peers: other
Autumn services, the `autumn` CLI, agents.

```toml
[iroh]
enabled = true
serve_app = true
allowed_peers = ["af06a3e3291714e4f356c19c9b15cd1951ec6e6662aa77be07547f289383341d"]
```

- The endpoint serves HTTP/3 on ALPN `h3`. The requests go through the same
  service as TCP requests, with the same middleware.
- `serve_app` needs `allowed_peers`. To serve any peer that can dial the
  endpoint, set `serve_app_to_any_peer = true`.
- Each request carries the peer's endpoint id. Take it with the `IrohPeer`
  extractor, which refuses a request that did not come over iroh with `403`,
  or with `OptionalIrohPeer`:

  ```rust
  use autumn_web::iroh::IrohPeer;

  async fn whoami(IrohPeer { endpoint_id, .. }: IrohPeer) -> String {
      endpoint_id.to_string()
  }
  ```

- `ConnectInfo<SocketAddr>` holds an IPv6 unique local address (`fd00::/8`)
  made from the endpoint id. Per-address rate limits and logs see each peer
  as its own client. The address routes nowhere.
- `Forwarded`, `X-Forwarded-*` and `X-Real-IP` are removed from each request.
  An iroh peer is never a trusted proxy.
- The request limits of `[server.http]` apply: head size and time, idle
  connections, `max_connections`. At shutdown, in-flight requests get
  `shutdown_timeout_secs` to finish, as on TCP.
- **0-RTT.** The endpoint accepts TLS early data, and iroh 1.5 has no
  switch to refuse it. rustls makes each session ticket single-use, so a
  captured early request can run at most once more, in a race. Autumn's own
  clients never send early data. A route that changes state and must not
  run twice uses an idempotency key (the `idempotency` feature).

## The cluster on iroh

```toml
[iroh]
enabled = true
bind_addr = "0.0.0.0:7947"

[cluster]
enabled = true
transport = "iroh"
secret = "a-shared-secret-at-least-16-bytes"
seed_peers = ["af06a3e3291714e4f356c19c9b15cd1951ec6e6662aa77be07547f289383341d@10.0.0.4:7947"]
```

See [Embedded Clustering](clustering.md#the-iroh-transport).

## Check it

`autumn doctor` has an `iroh` check. It fails when group or others can access
the key file (it warns with `allow_readable_secret_key`), when the file holds
no key, and when `[cluster] enabled = true` with `transport = "iroh"` is set
and `[iroh]` is off. It shows the relay and lookup modes.
