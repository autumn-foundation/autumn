# iroh: Dial Nodes by Public Key

iroh gives each process a QUIC endpoint whose address is an ed25519 public
key: the **endpoint id**. A peer dials the id. The TLS handshake proves that
the remote end holds the key. With a relay, iroh also goes through NAT.

Autumn uses one iroh endpoint per process. The cluster
(`[cluster] transport = "iroh"`) can run on it, the app can serve iroh
peers over it, and `http::Client` can call services at `iroh://` URLs. The
`autumn` CLI can reach a node over iroh too (see
[Reach a node from the CLI](#reach-a-node-from-the-cli)).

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
| `relay` | `"disabled"` | `"disabled"`, `"n0"` (n0's public relays), `"custom"`, or relay URLs: one URL, comma-separated URLs, or a list. |
| `relay_urls` | `[]` | The relays for `relay = "custom"`. Each starts with `https://`. Do not also put URLs in `relay`. |
| `address_lookup` | `"static"` | `"static"` (from config and from connections) or `"n0-dns"`. |
| `allowed_peers` | `[]` | Endpoint ids that may connect. Empty means no list. |
| `allow_readable_secret_key` | `false` | Boot with a key file that group or others can access, and warn. |
| `allow_http_relay` | `false` | Accept `http://` relay URLs, for a local or test relay. |
| `serve_app` | `false` | Serve the app to iroh peers, as HTTP/3 on ALPN `h3`. |
| `serve_app_to_any_peer` | `false` | With `serve_app`, serve any peer, with no `allowed_peers` list. |

Each key has an `AUTUMN_IROH__<KEY>` env override. `relay`, `relay_urls`
and `allowed_peers` take comma-separated values. A `relay` mode other than
`custom` from the env clears the relay URLs from TOML.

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
- `relay = ["https://relay.example.com"]` uses your own `iroh-relay`
  servers. `relay = "custom"` with `relay_urls` is the same. Do not set both.

`address_lookup = "n0-dns"` publishes the endpoint's addresses to n0's
DNS, and resolves peers from it. Then a bare `<endpoint-id>` is enough to
dial.

## Who may connect

`allowed_peers` applies to every protocol that registers on the endpoint. A
peer not on the list completes the handshake, then the node closes the
connection. No protocol handler sees it. When you set the list, add the
cluster nodes too.

Each refusal counts in `autumn_iroh_refused_peers_total`, on
`/actuator/metrics` and `/actuator/prometheus`:

| Metric | Kind | Notes |
| --- | --- | --- |
| `autumn_iroh_refused_peers_total` | counter | Connections closed because the peer may not connect. Labelled `alpn`: `h3` for the app, `autumn/cluster/1` for the cluster. A series starts at zero when its protocol registers. |

The node also logs a warning with the peer's endpoint id. It logs the first
refusal of each protocol and then each 100th, so alert on the counter.

With no `allowed_peers`, the cluster accepts only its seeds and the members
that it knows, unless `[cluster] accept_any_iroh_peer = true`. See
[who may connect over iroh](clustering.md#who-may-connect-over-iroh).

The endpoint asks each new client to prove its address (a QUIC retry) before
the handshake. This adds one round trip to a new connection. A flood from
spoofed addresses then holds no handshake slot.

An unknown protocol (ALPN) fails the handshake, and the client gets the error
at once.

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
- A request whose host is the node's endpoint id passes
  `[security.trusted_hosts]`: the handshake proved that the peer dialed that
  key. `http::Client` and the CLI send that host. Another host goes through
  the check. MCP's host check does the same.
- The request limits of `[server.http]` apply: head size and time, idle
  connections, `max_connections`. At shutdown, in-flight requests get
  `shutdown_timeout_secs` to finish, as on TCP.
- **0-RTT.** The endpoint keeps no TLS session tickets, so Autumn's own
  clients (`http::Client`, the gateway, the cluster, the CLI) never send
  early data. Another iroh client can, and the server accepts it: iroh has no
  switch to refuse it. A request runs only after the handshake ends. A replay
  of captured packets cannot end the handshake, so a replayed early request
  never runs. If you accept connections yourself through
  `IrohNode::endpoint()`, do not call `into_0rtt` on them: it gives out early
  data before the handshake ends.
- **Rate limits.** `[security.rate_limit]` keys on the peer's `fd00::/8`
  address, so each endpoint id has its own bucket. A forwarded header cannot
  move a request to another bucket. A new endpoint id costs nothing, so set
  `allowed_peers` to limit who can call.

## Call a service over iroh

`autumn_web::http::Client` sends a request to an `iroh://` URL as HTTP/3
on ALPN `h3`, through the app's `[iroh]` endpoint. It is the client half of
`serve_app`. Put the URL in `[http.client.base_urls]` and a named client,
or a `wire_client!` on it, calls the service:

```toml
[iroh]
enabled = true

[http.client.base_urls]
orders = "iroh://af06a3e3291714e4f356c19c9b15cd1951ec6e6662aa77be07547f289383341d@10.0.0.5:7947"
```

```rust
use autumn_web::http::Client;
use autumn_web::AppState;

async fn order_count(state: &AppState) -> Result<String, autumn_web::http::ClientError> {
    let client = Client::from_state(state).named("orders");
    Ok(client.get("/orders/count").send().await?.text())
}
```

- `iroh://<endpoint-id>@<ip:port>/path` dials that address.
  `iroh://<endpoint-id>/path` dials by id only, so it needs a relay or
  address lookup (see [Peer addresses](#peer-addresses)).
- A call goes only to a peer the app named: an endpoint id in
  `[iroh] allowed_peers`, in `[http.client.base_urls]`, or in the client's
  base URL. A request carries this node's identity, so a URL from a user
  could otherwise reach any service that trusts this node.
  `Client::allow_any_iroh_peer()` removes the limit. Use it only for URLs
  that do not come from a user.
- The handshake proves that the peer holds the key of the endpoint id in the
  URL. A different key at the address fails the call, with no retry.
- The callee lists this node's endpoint id in its `allowed_peers`, or sets
  `serve_app_to_any_peer = true`.
- `Client::from_state` uses the app's endpoint. A client built in another
  way calls `with_iroh(node)`. Without an endpoint, or without the `iroh`
  feature, the call fails with `ClientError::Iroh`.
- One connection per peer stays open and carries all requests to it. A
  closed connection is dialed again.
- Retries, the request deadline, the client throttle and the circuit
  breaker apply as on HTTPS. Retry budgets and the breaker are keyed on the
  endpoint id. A request that failed after it was sent is retried only when
  its method is idempotent.
- A peer that stops without a close (a crash, a lost host) acknowledges
  nothing. After 5 seconds without an acknowledgement, the client closes the
  connection and the requests on it fail. The next attempt dials the peer
  again. A slow answer does not count: the peer still acknowledges.
- The client sends the endpoint id as the authority, so a `Host` header is
  dropped. A `3xx` comes back as it is: the client does not follow
  redirects on iroh. `pin_to`, `get_ssrf_safe` and `follow_redirects` fail
  with `ClientError::Iroh`.

## Reach a node from the CLI

The `autumn` CLI can reach `/actuator`, MCP and other routes of an app that
serves iroh peers (`serve_app = true`). The node needs no open TCP port. It
needs a fixed UDP port in `bind_addr` (for example `0.0.0.0:7947`), or a
relay. The app logs its dial address at boot.

Install the CLI with the `iroh` feature:

```bash
cargo install autumn-cli --features iroh
```

The CLI has its own endpoint id. Print it:

```bash
autumn iroh id
```

Add the id to the node's `allowed_peers` (env:
`AUTUMN_IROH__ALLOWED_PEERS`, comma-separated). Each machine has its own id.
Add each one.

The CLI creates its secret key on first use. The file is
`autumn/iroh/cli.key` in the user config directory (`~/.config` on Linux,
`~/Library/Application Support` on macOS, `%APPDATA%` on Windows). On Unix,
the file has mode `0600`. `--iroh-key <path>` (env: `AUTUMN_CLI_IROH_KEY`)
selects another file.

`autumn monitor` and `autumn export` take an `iroh://` URL. The URL names
the node only. It has no path.

```bash
autumn monitor --url iroh://<endpoint-id>@203.0.113.7:7947
```

For other tools, `autumn iroh forward` opens a local HTTP port to the node:

```bash
autumn iroh forward iroh://<endpoint-id>@203.0.113.7:7947
curl http://127.0.0.1:7070/actuator/health
```

- An MCP client uses `http://127.0.0.1:7070/mcp`.
- Each request goes to the node as HTTP/3 over iroh. The node sees the
  CLI's endpoint id as the caller.
- The port listens on loopback (`--listen`, default `127.0.0.1:7070`). Each
  process on this machine that can reach the port calls the node as the
  CLI's endpoint id. To listen on another address, pass
  `--allow-non-loopback`.
- The port refuses browser requests from other sites, so a web page cannot
  use the CLI's identity. It accepts a `Host` of `localhost` or an IP
  address only, and refuses an `Origin` of another site and a
  `Sec-Fetch-Site` of `cross-site` or `same-site`.
- A browser sends its cookies for `127.0.0.1` to each local port. Do not
  open the port in a browser that holds sessions for other local apps.
- A request body over 16 MiB gets `413`. A response body over 64 MiB gets
  `502`. More than 64 requests in progress get `503`.
- A failed dial or a failed request gets `502`. A node that does not list
  the CLI's id in `allowed_peers` also gives `502`.
- A request that does not complete in `--timeout-secs` seconds (default 60)
  gets `504`. `monitor` and `export` use 60.
- The gateway sends the response only when it has the full body.
  Server-sent events and WebSockets do not work through the port.
- A `Location` header from the node names `https://<endpoint-id>/...`. A
  browser cannot follow it.
- The REPL (`autumn console --repl`) runs on your machine against the
  database, not on the node. It does not go over iroh.

To reach a node behind NAT, the CLI and the node need a relay. The CLI uses
no relay by default. Set the same relays as the node:

| Flag | Env | Meaning |
| --- | --- | --- |
| `--iroh-relay` | `AUTUMN_CLI_IROH_RELAY` | `disabled` (default), `n0`, or relay URLs, comma-separated. |
| `--iroh-allow-http-relay` | | Accept `http://` relay URLs. |
| `--iroh-n0-dns` | | Publish the CLI's addresses to the DNS of n0, and find peers there. |
| `--iroh-key` | `AUTUMN_CLI_IROH_KEY` | The CLI's secret key file. |

By default (no relay, no `--iroh-n0-dns`), the CLI talks to no third party.

To dial by id only, the node also needs `relay = "n0"` and
`address_lookup = "n0-dns"`. A relay is not a directory.

```bash
autumn iroh forward <endpoint-id> --iroh-relay n0 --iroh-n0-dns
```

`autumn_web::iroh::Gateway` is the same port as a library type, for your
own tools. It needs the `iroh` and `http-client` features.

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

The node at `10.0.0.4` must also name this node in its `seed_peers`: a node
accepts only the peers that it knows. See
[who may connect over iroh](clustering.md#who-may-connect-over-iroh).

## Check it

`autumn doctor` has an `iroh` check. It fails when:

- group or others can access the key file (it warns with
  `allow_readable_secret_key`);
- the file holds no key;
- `relay` is not valid;
- `[cluster] enabled = true` with `transport = "iroh"` is set and `[iroh]` is
  off;
- `serve_app = true` has no `allowed_peers` and no `serve_app_to_any_peer`.
  Boot checks this also when `[iroh]` is off.

It warns when `serve_app_to_any_peer` or `[cluster] accept_any_iroh_peer`
admits any peer and `allowed_peers` is empty. It also warns when a cluster on
iroh has no `seed_peers` (it then admits no peer), and when doctor cannot
read the key file. It shows all the warnings at once, and the relay and
lookup modes.
