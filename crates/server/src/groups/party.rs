//! Study groups, the pure part: membership, invitations, and the two sharing rules other modules
//! call (kill / quest credit to mates nearby, and a dungeon cache split across accounts).
//!
//! Players are keyed by their `PlayerId` (stable for a session; a body parked by session resume
//! keeps it). A group lives while it has two members; the last one left alone leaves it.

use std::collections::{HashMap, HashSet};

use bevy::prelude::*;
use shared::net::PlayerWorld;

/// An invitation waits this long for an answer (s).
pub const INVITE_S: f32 = 60.0;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Group {
    pub id: u32,
    pub leader: u64,
    /// In joining order (the leader first when it founded the group).
    pub members: Vec<u64>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Invite {
    pub from: u64,
    pub at: f32,
}

/// Every study group on the server.
#[derive(Resource, Default, Debug)]
pub struct Groups {
    pub groups: HashMap<u32, Group>,
    pub of: HashMap<u64, u32>,
    /// Invitee → invitation (one at a time; a newer one replaces it).
    pub invites: HashMap<u64, Invite>,
    next: u32,
}

/// Why a group command was refused (the player's line).
pub type Refusal = &'static str;

impl Groups {
    pub fn group_of(&self, id: u64) -> Option<&Group> {
        self.of.get(&id).and_then(|g| self.groups.get(g))
    }

    /// My mates (not me), empty without a group.
    pub fn mates(&self, id: u64) -> Vec<u64> {
        self.group_of(id).map(|g| g.members.iter().copied().filter(|m| *m != id).collect()).unwrap_or_default()
    }

    pub fn same_group(&self, a: u64, b: u64) -> bool {
        a != b && self.of.get(&a).is_some_and(|g| self.of.get(&b) == Some(g))
    }

    pub fn invite(&mut self, from: u64, to: u64, max: usize, now: f32) -> Result<(), Refusal> {
        if from == to {
            return Err("You can't invite yourself.");
        }
        if self.same_group(from, to) {
            return Err("They are in your study group already.");
        }
        if self.of.contains_key(&to) {
            return Err("They are in another study group.");
        }
        if let Some(g) = self.group_of(from) {
            if g.leader != from {
                return Err("Only the group's leader can invite.");
            }
            if g.members.len() >= max {
                return Err("Your study group is full.");
            }
        }
        self.invites.insert(to, Invite { from, at: now });
        Ok(())
    }

    /// Accepts my invitation: the group I joined (founded with the inviter if they had none).
    pub fn accept(&mut self, me: u64, max: usize, now: f32) -> Result<u32, Refusal> {
        let inv = self.invites.remove(&me).filter(|i| now - i.at <= INVITE_S).ok_or("Nobody has invited you to a study group.")?;
        if self.of.contains_key(&me) {
            return Err("Leave your study group first.");
        }
        let id = match self.of.get(&inv.from).copied() {
            Some(g) => {
                let group = self.groups.get_mut(&g).ok_or("That study group broke up.")?;
                if group.members.len() >= max {
                    return Err("That study group is full.");
                }
                group.members.push(me);
                g
            }
            None => {
                self.next += 1;
                let g = self.next;
                self.groups.insert(g, Group { id: g, leader: inv.from, members: vec![inv.from, me] });
                self.of.insert(inv.from, g);
                g
            }
        };
        self.of.insert(me, id);
        Ok(id)
    }

    pub fn decline(&mut self, me: u64) -> Option<u64> {
        self.invites.remove(&me).map(|i| i.from)
    }

    /// Leaves my group: (group id, who is left in it). A group of one disbands; a leaving leader
    /// hands the lead to the next member.
    pub fn leave(&mut self, me: u64) -> Option<(u32, Vec<u64>)> {
        let g = self.of.remove(&me)?;
        let group = self.groups.get_mut(&g)?;
        group.members.retain(|m| *m != me);
        if group.leader == me
            && let Some(first) = group.members.first()
        {
            group.leader = *first;
        }
        let left = group.members.clone();
        if left.len() < 2 {
            for m in &left {
                self.of.remove(m);
            }
            self.groups.remove(&g);
        }
        Some((g, left))
    }

    pub fn kick(&mut self, leader: u64, target: u64) -> Result<(u32, Vec<u64>), Refusal> {
        let g = self.group_of(leader).ok_or("You aren't in a study group.")?;
        if g.leader != leader {
            return Err("Only the group's leader can do that.");
        }
        if !g.members.contains(&target) || target == leader {
            return Err("They aren't in your study group.");
        }
        self.leave(target).ok_or("They aren't in your study group.")
    }

    pub fn lead(&mut self, leader: u64, target: u64) -> Result<(), Refusal> {
        let g = self.of.get(&leader).copied().ok_or("You aren't in a study group.")?;
        let group = self.groups.get_mut(&g).ok_or("You aren't in a study group.")?;
        if group.leader != leader {
            return Err("Only the group's leader can do that.");
        }
        if !group.members.contains(&target) || target == leader {
            return Err("They aren't in your study group.");
        }
        group.leader = target;
        Ok(())
    }

    /// Drops invitations past their time; the invitees.
    pub fn expire(&mut self, now: f32) -> Vec<(u64, u64)> {
        let old: Vec<(u64, u64)> = self.invites.iter().filter(|(_, i)| now - i.at > INVITE_S).map(|(to, i)| (*to, i.from)).collect();
        for (to, _) in &old {
            self.invites.remove(to);
        }
        old
    }
}

/// Where a player's body is: (id, feet, world).
pub type Body<'a> = (u64, Vec3, &'a PlayerWorld);

/// The mates of anyone in `who` standing within `r` of `at` in `world` who aren't in `who` yet
/// (the kill credit and quest share: a study group fights as one).
pub fn mates_near(mates: impl Fn(u64) -> Vec<u64>, who: &HashSet<u64>, at: Vec3, world: &PlayerWorld, r: f32, bodies: &[Body]) -> Vec<u64> {
    let mut out = vec![];
    for &p in who {
        for m in mates(p) {
            if who.contains(&m) || out.contains(&m) {
                continue;
            }
            if bodies.iter().any(|(id, pos, w)| *id == m && *w == world && pos.distance(at) <= r) {
                out.push(m);
            }
        }
    }
    out.sort_unstable();
    out
}

/// Fun pass 2: whose turn a drop is: the killer and the mates near the kill, by id, the `turn`-th
/// (wrapping). Every mate gets one drop in each round, whoever landed the blows.
pub fn loot_turn(killer: u64, near: &[u64], turn: u64) -> u64 {
    let mut ring: Vec<u64> = near.iter().copied().chain(std::iter::once(killer)).collect();
    ring.sort_unstable();
    ring.dedup();
    ring[(turn % ring.len() as u64) as usize]
}

/// One share of a split cache.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Share {
    pub player: u64,
    pub gold: u32,
    pub items: Vec<String>,
}

/// A dungeon cache opened by a study group member, shared with the mates present: one share per
/// distinct **account** (an alt adds nothing; the opener's character takes its account's share),
/// the roll's gold split evenly (the remainder to the opener: the total never grows) and its items
/// dealt round-robin from the opener. `sharers` = (player, account, purse still open today), the
/// opener first. A share whose account's purse is spent today gets no gold; that gold is not paid
/// to anyone (the same as a solo opener whose purse is spent).
pub fn split_cache(sharers: &[(u64, i64, bool)], gold: u32, items: &[String]) -> Vec<Share> {
    let mut seen = HashSet::new();
    let takers: Vec<(u64, bool)> = sharers.iter().filter(|(_, acct, _)| seen.insert(*acct)).map(|(p, _, open)| (*p, *open)).collect();
    if takers.is_empty() {
        return vec![];
    }
    let n = takers.len() as u32;
    let each = gold / n;
    let rest = gold - each * n;
    let mut out: Vec<Share> = takers.iter().enumerate().map(|(i, (p, open))| Share { player: *p, gold: if *open { each + if i == 0 { rest } else { 0 } } else { 0 }, items: vec![] }).collect();
    for (i, it) in items.iter().enumerate() {
        out[i % takers.len()].items.push(it.clone());
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn drops_go_round_the_group() {
        // Ada (1) lands every killing blow; Ben (2) and Cal (3) stand by.
        let got: Vec<u64> = (0..6).map(|t| loot_turn(1, &[2, 3], t)).collect();
        assert_eq!(got, vec![1, 2, 3, 1, 2, 3], "one drop each per round, whoever kills");
        assert_eq!(loot_turn(7, &[], 5), 7, "alone: the killer");
        assert_eq!(loot_turn(2, &[1, 2], 1), 2, "the killer counts once");
    }

    #[test]
    fn invite_accept_leave_and_lead() {
        let mut g = Groups::default();
        assert_eq!(g.invite(1, 1, 5, 0.0), Err("You can't invite yourself."));
        g.invite(1, 2, 5, 0.0).unwrap();
        let id = g.accept(2, 5, 1.0).unwrap();
        assert_eq!(g.group_of(1).unwrap().members, vec![1, 2]);
        assert_eq!(g.group_of(2).unwrap().leader, 1);
        assert!(g.same_group(1, 2) && !g.same_group(1, 1));
        assert_eq!(g.invite(2, 3, 5, 2.0), Err("Only the group's leader can invite."));
        g.invite(1, 3, 3, 2.0).unwrap();
        assert_eq!(g.accept(3, 3, 3.0), Ok(id));
        assert_eq!(g.invite(1, 4, 3, 4.0), Err("Your study group is full."));
        // An invitation times out.
        g.invite(1, 4, 5, 4.0).unwrap();
        assert_eq!(g.accept(4, 5, 4.0 + INVITE_S + 1.0), Err("Nobody has invited you to a study group."));
        // Lead, kick, leave.
        assert_eq!(g.lead(2, 3), Err("Only the group's leader can do that."));
        g.lead(1, 3).unwrap();
        assert_eq!(g.kick(1, 2), Err("Only the group's leader can do that."));
        assert_eq!(g.kick(3, 2), Ok((id, vec![1, 3])));
        assert!(g.group_of(2).is_none());
        // The leader leaves: the lead passes on; a group of one disbands.
        assert_eq!(g.leave(3), Some((id, vec![1])));
        assert!(g.groups.is_empty() && g.of.is_empty());
    }

    #[test]
    fn no_poaching_another_groups_member() {
        let mut g = Groups::default();
        g.invite(1, 2, 5, 0.0).unwrap();
        g.accept(2, 5, 0.0).unwrap();
        assert_eq!(g.invite(3, 2, 5, 0.0), Err("They are in another study group."));
        assert_eq!(g.invite(1, 2, 5, 0.0), Err("They are in your study group already."));
    }

    #[test]
    fn credit_reaches_mates_nearby_only() {
        let mut g = Groups::default();
        g.invite(1, 2, 5, 0.0).unwrap();
        g.accept(2, 5, 0.0).unwrap();
        g.invite(1, 3, 5, 0.0).unwrap();
        g.accept(3, 5, 0.0).unwrap();
        let ov = PlayerWorld::Overland;
        let dg = PlayerWorld::Dungeon("D".into());
        // 2 is near; 3 is far; 4 (not a mate) is near.
        let bodies: Vec<Body> = vec![(1, Vec3::ZERO, &ov), (2, Vec3::new(30.0, 0.0, 0.0), &ov), (3, Vec3::new(300.0, 0.0, 0.0), &ov), (4, Vec3::ZERO, &ov)];
        let who: HashSet<u64> = [1].into();
        assert_eq!(mates_near(|p| g.mates(p), &who, Vec3::ZERO, &ov, 60.0, &bodies), vec![2]);
        // Another world doesn't count.
        let bodies: Vec<Body> = vec![(1, Vec3::ZERO, &dg), (2, Vec3::ZERO, &ov)];
        assert!(mates_near(|p| g.mates(p), &who, Vec3::ZERO, &dg, 60.0, &bodies).is_empty());
        // Already credited: not twice.
        let who: HashSet<u64> = [1, 2].into();
        let bodies: Vec<Body> = vec![(2, Vec3::ZERO, &ov)];
        assert!(mates_near(|p| g.mates(p), &who, Vec3::ZERO, &ov, 60.0, &bodies).is_empty());
    }

    #[test]
    fn a_split_cache_never_pays_more_and_alts_add_nothing() {
        let items: Vec<String> = ["a", "b", "c"].iter().map(|s| s.to_string()).collect();
        // Three accounts, the second has two characters present (an alt).
        let s = split_cache(&[(1, 10, true), (2, 20, true), (3, 20, true), (4, 30, true)], 100, &items);
        assert_eq!(s.len(), 3, "one share per account");
        assert_eq!(s.iter().map(|x| x.gold).sum::<u32>(), 100, "the roll's gold, not more");
        assert_eq!(s[0].gold, 34);
        assert!(s.iter().all(|x| x.player != 3), "the alt gets nothing");
        assert_eq!(s.iter().map(|x| x.items.len()).sum::<usize>(), 3);
        // A spent purse: that share's gold is not paid (and not handed to others).
        let s = split_cache(&[(1, 10, true), (2, 20, false)], 10, &items);
        assert_eq!((s[0].gold, s[1].gold), (5, 0));
        // Alone: the whole roll.
        let s = split_cache(&[(1, 10, true)], 7, &items);
        assert_eq!((s[0].gold, s[0].items.len()), (7, 3));
        assert!(split_cache(&[], 7, &items).is_empty());
    }
}
