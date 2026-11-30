use vstd::prelude::*;

verus! {

// What `Db` does with its connection when it drops (issue #3844).
//
// The runtime is `discard_on_release` and `impl Drop for Db` in
// `crates/autumn-web/src/db.rs`. A connection that holds an open app
// transaction must not go back to the idle queue: it keeps its locks until
// the pool hands it out again. `Db` closes it instead.
//
// The proofs show:
//
// - The idle queue never gets a connection with an open app transaction.
// - A clean connection always goes back to the queue.
// - A transactional-test connection always goes back to the queue.

/// The state of one connection when its `Db` drops.
pub struct Conn {
    /// The server holds an open app transaction on this session.
    pub app_tx_open: bool,
    /// The connection is in a transactional `TestApp`.
    pub test_tx: bool,
    /// A `Db::tx` future was dropped before it finished.
    pub poisoned: bool,
    /// diesel reports an open non-test transaction, an error state, or a
    /// cancelled `BEGIN`/`COMMIT`/`ROLLBACK`.
    pub tx_broken: bool,
}

/// What `Db` can see agrees with the server. An app transaction opened
/// through diesel shows as `tx_broken`; one in a cancelled `Db::tx` also sets
/// `poisoned`. A raw `BEGIN` sent as SQL is out of scope.
pub open spec fn observed(c: Conn) -> bool {
    c.app_tx_open && !c.test_tx ==> (c.poisoned || c.tx_broken)
}

/// `discard_on_release` in `crates/autumn-web/src/db.rs`.
pub open spec fn discard(c: Conn) -> bool {
    !c.test_tx && (c.poisoned || c.tx_broken)
}

/// The connection holds locks that other sessions can wait on.
pub open spec fn leaks(c: Conn) -> bool {
    c.app_tx_open && !c.test_tx
}

/// No idle connection leaks.
pub open spec fn idle_clean(idle: Seq<Conn>) -> bool {
    forall|i: int| 0 <= i < idle.len() ==> !leaks(idle[i])
}

/// `Db` drops: the connection goes back to the idle queue or is closed.
pub open spec fn release(idle: Seq<Conn>, c: Conn) -> Seq<Conn> {
    if discard(c) {
        idle
    } else {
        idle.push(c)
    }
}

/// A release keeps the idle queue clean.
pub proof fn release_keeps_idle_clean(idle: Seq<Conn>, c: Conn)
    requires
        idle_clean(idle),
        observed(c),
    ensures
        idle_clean(release(idle, c)),
{
    if !discard(c) {
        let next = idle.push(c);
        assert forall|i: int| 0 <= i < next.len() implies !leaks(next[i]) by {
            if i < idle.len() {
                assert(next[i] == idle[i]);
            }
        }
    }
}

/// A clean connection goes back to the queue, so there is no reconnect storm.
pub proof fn clean_connection_is_kept(c: Conn)
    requires
        !c.poisoned,
        !c.tx_broken,
    ensures
        !discard(c),
{}

/// A transactional test keeps its one connection, and with it its data.
pub proof fn test_connection_is_kept(c: Conn)
    requires
        c.test_tx,
    ensures
        !discard(c),
{}

/// The runtime decision.
fn discard_on_release(test_tx: bool, poisoned: bool, tx_broken: bool) -> (r: bool)
    ensures
        r == discard(Conn { app_tx_open: false, test_tx, poisoned, tx_broken }),
{
    !test_tx && (poisoned || tx_broken)
}

fn main() {}

} // verus!
