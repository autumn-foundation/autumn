# ADR 0053: One iroh Endpoint per Process, and the Cluster on It

- Status: Accepted
- Date: 2026-11-28
- Deciders: Autumn maintainers
- Tags: cluster, networking, security, iroh

## Context

Issue [#3818](https://github.com/autumn-foundation/autumn/issues/3818).

The cluster dials peers by `ip:port`. A node that its peers cannot dial
(behind NAT, or on a container network that publishes one port) makes a
one-way cluster: it sends pushes, and it never gets any back.

iroh 1.5 gives a process a QUIC endpoint whose address is an ed25519 public
key. The handshake proves the key. With a relay, iroh goes through NAT.

## Options

1. Use `iroh::protocol::Router`. Rejected: it owns the accept loop, and we
   need a per-ALPN allow-list and a bound on handshakes in progress.
2. Use iroh with its default features. Rejected: `portmapper` and `metrics`
   add crates that the default config does not use.
3. One `IrohNode` per process, with its own ALPN registry and accept loop,
   on `iroh` with `default-features = false, features = ["tls-ring"]`.

## Decision

Option 3.

- `[iroh]` binds one endpoint. The secret key file is created `0600`. A file
  that group or others can access is refused, unless the app sets
  `allow_readable_secret_key` (it then warns). An `http://` relay needs
  `allow_http_relay`.
- The relay is off and the address lookup is static by default. The
  endpoint then talks to no third party. `n0` relays, custom relays and n0 DNS
  are opt-ins.
- Each protocol registers an ALPN. An unknown ALPN fails the handshake. A
  per-ALPN allow-list closes other peers after the handshake, before a
  handler sees them. `[iroh] allowed_peers` is the list for every ALPN that
  registers with `register`.
- An unvalidated client gets a QUIC retry before it takes a handshake
  slot. Before #3881 this happened only under load. A post-quantum
  ClientHello needs two packets, and the QUIC layer sends a handshake
  failure only to a proved address, so each client now proves it first.
- `[cluster] transport = "iroh"` uses ALPN `autumn/cluster/1`. One QUIC uni
  stream carries one frame. The envelope, the MAC, the queues and the
  farewell lane do not change.
- One connection to a peer carries frames in both directions. The writer
  uses an open connection before it dials. This removes the one-way cluster.
- `PeerTransport` gets three hooks with defaults that keep TCP as it was:
  `advertise_addr`, `dial_targets` and `verify_sender`.
- `verify_sender` refuses a frame whose sender's own record names another
  endpoint id than the connection, or that has no such record
  (`reason="sender"`). The check runs before the replay watermark moves. It does not stop a
  holder of the secret from gossiping false records about other nodes. The
  victim refutes those at a higher incarnation. Per-record signatures would
  stop it, and are out of scope.
- The endpoint closes after the cluster departs, because the farewell goes
  on it.
- The cluster accepts a connection only from a known peer: a seed, or a
  member that the node learned from a frame with a valid MAC. When
  `[iroh] allowed_peers` is set, it replaces this list for connections in.
  `[cluster] accept_any_iroh_peer` is the explicit opt-in for open join. The
  cost is that a joining node must be in the seeds of a node that it dials.
  If it is not, the operator must set the opt-in. A node that a peer refuses
  waits longer between each dial.
- The endpoint accepts 0-RTT data; iroh has no switch to refuse it. A handler
  gets a connection only after the handshake ends, so replayed early data
  never reaches it (see ADR 0054). The endpoint keeps no TLS tickets, so its
  own connections never send 0-RTT data. The cluster does not depend on
  either: the replay watermark drops a replayed frame.

## Consequences

- The feature is additive and off by default (`iroh`).
- ring stays the only TLS backend. iroh adds ed25519 and other primitives
  for its keys and relays. (Superseded by ADR 0056: the endpoint now uses
  the `aws-lc-rs` provider with post-quantum key exchange.)
- A node with a static `node_id` keeps its id when its key changes. Its new
  record wins at a higher incarnation, as an address change does on TCP. But
  a new key is a new endpoint id, and peers refuse an id that they do not
  know. Keep the key on a persistent volume, put the new id in the seeds, or
  set `accept_any_iroh_peer`.
- A node that restarts knows only its seeds until a seed answers. Give each
  node more than one seed.
- Serving the app over iroh and the `iroh://` client scheme build on
  `IrohNode` in later work.
