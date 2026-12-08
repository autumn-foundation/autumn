use vstd::prelude::*;

verus! {

// The release of one slot ownership that several fleets share (issue
// #3826).
//
// The runtime is `ReleaseVotes` in `crates/autumn-web/src/db/fleet_ownership.rs`, and
// `DatabaseFleet::install_ownership` and `release_ownership` in
// `crates/autumn-web/src/db/fleet.rs`. Every fleet of an app that runs ownership joins
// one `FleetOwnership`, so a slot has one owner and one epoch for every
// engine. At shutdown each fleet votes once: ready when it has shipped
// everything and is the last process on its volume. The ranges are released
// only after the last vote, and only when every vote was ready. Else the
// leases lapse, as they do for one fleet that is not ready.
//
// A fleet is a number. The model leaves out the store call of the release
// and the volume locks; the unit tests check those parts. The proofs show:
//
// - The ranges are released at most once.
// - A release comes only after every member voted, and voted ready.
// - A member that votes not ready stops the release for good.
// - With one member, the rule is the rule of one fleet: the vote releases
//   exactly when it is ready.
// - No member joins after the first vote, so a late fleet cannot be left
//   out of the count.

pub struct State {
    pub members: Set<nat>,
    pub voted: Set<nat>,
    /// A member voted not ready.
    pub veto: bool,
    pub releases: nat,
}

pub enum Op {
    /// `install_ownership` of the fleet `m`.
    Join { m: nat },
    /// `release_ownership` of the fleet `m`.
    Vote { m: nat, ready: bool },
}

/// `ReleaseVotes::join`: refused after the first vote, and for a member.
pub open spec fn can_join(s: State, m: nat) -> bool {
    s.voted.is_empty() && !s.members.contains(m)
}

/// `ReleaseVotes::vote`: one vote per member.
pub open spec fn can_vote(s: State, m: nat) -> bool {
    s.members.contains(m) && !s.voted.contains(m)
}

/// The vote of `m` is the last one, and no vote said not ready.
pub open spec fn releases_now(s: State, m: nat, ready: bool) -> bool {
    can_vote(s, m) && ready && !s.veto && s.voted.insert(m) == s.members
}

pub open spec fn apply(s: State, op: Op) -> State {
    match op {
        Op::Join { m } => if can_join(s, m) {
            State { members: s.members.insert(m), ..s }
        } else {
            s
        },
        Op::Vote { m, ready } => if can_vote(s, m) {
            State {
                members: s.members,
                voted: s.voted.insert(m),
                veto: s.veto || !ready,
                releases: if releases_now(s, m, ready) {
                    s.releases + 1
                } else {
                    s.releases
                },
            }
        } else {
            s
        },
    }
}

/// The invariant: the votes are of members, and a release happened only
/// with every member voted and no veto.
pub open spec fn inv(s: State) -> bool {
    s.voted.subset_of(s.members) && s.releases <= 1 && (s.releases == 1 ==> s.voted == s.members
        && !s.veto && !s.voted.is_empty())
}

pub open spec fn initial() -> State {
    State { members: Set::empty(), voted: Set::empty(), veto: false, releases: 0 }
}

pub open spec fn run(s: State, ops: Seq<Op>) -> State
    decreases ops.len(),
{
    if ops.len() == 0 {
        s
    } else {
        run(apply(s, ops[0]), ops.subrange(1, ops.len() as int))
    }
}

proof fn initial_holds()
    ensures
        inv(initial()),
{
}

/// After a release, every member voted, so no vote can follow.
proof fn no_vote_after_a_release(s: State, m: nat)
    requires
        inv(s),
        s.releases == 1,
    ensures
        !can_vote(s, m),
{
}

proof fn apply_keeps_inv(s: State, op: Op)
    requires
        inv(s),
    ensures
        inv(apply(s, op)),
{
    match op {
        Op::Join { m } => {
            if can_join(s, m) {
                assert(s.releases == 0);
            }
        },
        Op::Vote { m, ready } => {
            if can_vote(s, m) {
                if s.releases == 1 {
                    no_vote_after_a_release(s, m);
                }
                let t = apply(s, op);
                assert(t.voted.subset_of(t.members));
                assert(t.voted.contains(m));
            }
        },
    }
}

/// Over any sequence of joins and votes, the invariant holds.
pub proof fn run_keeps_inv(s: State, ops: Seq<Op>)
    requires
        inv(s),
    ensures
        inv(run(s, ops)),
    decreases ops.len(),
{
    if ops.len() > 0 {
        apply_keeps_inv(s, ops[0]);
        run_keeps_inv(apply(s, ops[0]), ops.subrange(1, ops.len() as int));
    }
}

/// The ranges are released at most once, and only with every vote in and
/// every vote ready.
pub proof fn at_most_one_release_and_only_when_all_are_ready(ops: Seq<Op>)
    ensures
        run(initial(), ops).releases <= 1,
        run(initial(), ops).releases == 1 ==> run(initial(), ops).voted == run(
            initial(),
            ops,
        ).members && !run(initial(), ops).veto,
{
    initial_holds();
    run_keeps_inv(initial(), ops);
}

/// A vote that is not ready never releases, and keeps every later vote from
/// releasing.
pub proof fn a_veto_holds(s: State, m: nat, op: Op)
    requires
        inv(s),
        can_vote(s, m),
    ensures
        apply(s, Op::Vote { m, ready: false }).releases == s.releases,
        apply(s, Op::Vote { m, ready: false }).veto,
        apply(apply(s, Op::Vote { m, ready: false }), op).releases == s.releases,
{
    let t = apply(s, Op::Vote { m, ready: false });
    match op {
        Op::Join { m: j } => {},
        Op::Vote { m: v, ready } => {
            assert(!releases_now(t, v, ready));
        },
    }
}

/// A member that has not voted keeps the ranges held.
pub proof fn a_missing_vote_blocks_the_release(s: State, m: nat, other: nat, ready: bool)
    requires
        inv(s),
        can_vote(s, m),
        s.members.contains(other),
        other != m,
        !s.voted.contains(other),
    ensures
        !releases_now(s, m, ready),
{
    assert(!s.voted.insert(m).contains(other));
}

/// One fleet: its vote releases exactly when it is ready.
pub proof fn one_member_is_the_old_rule(m: nat, ready: bool)
    ensures
        ({
            let s = apply(initial(), Op::Join { m });
            releases_now(s, m, ready) == ready
        }),
{
    let s = apply(initial(), Op::Join { m });
    assert(s.members == Set::<nat>::empty().insert(m));
    assert(s.voted.insert(m) =~= s.members);
}

/// No fleet joins after the first vote.
pub proof fn no_join_after_a_vote(s: State, m: nat, j: nat, ready: bool)
    requires
        can_vote(s, m),
    ensures
        !can_join(apply(s, Op::Vote { m, ready }), j),
{
    assert(apply(s, Op::Vote { m, ready }).voted.contains(m));
}

fn main() {
}

} // verus!
