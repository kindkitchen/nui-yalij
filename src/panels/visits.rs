//! One viewer's visited frames. A split tree has just one tally and one clock. Only completed visit time is stored on disk.
use std::{
    cmp::Reverse,
    collections::{HashMap, HashSet},
    time::{Duration, Instant},
};

use ::kdl::KdlNode;

use crate::{
    global::{check, children, optional_string, positive},
    kdl::node,
    state::Place,
};

const LIMIT: usize = 20;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Order {
    #[default]
    Last,
    Most,
    Long,
}

impl Order {
    pub const ALL: [Self; 3] = [Self::Last, Self::Most, Self::Long];

    pub fn name(self) -> &'static str {
        match self {
            Self::Last => "last-visited",
            Self::Most => "most-visited",
            Self::Long => "long-visited",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Tally {
    /// A visit returns to the last focused member, not always the first leaf.
    member: Option<u64>,
    count: u64,
    millis: u64,
}

#[derive(Clone, Copy)]
pub struct Ranked {
    pub place: Place,
    pub count: u64,
    pub millis: u64,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Visits {
    recent: Vec<Place>,
    totals: HashMap<Place, Tally>,
    current: Option<(Place, Instant)>,
    pub open: bool,
    pub order: Order,
    selected: Option<Place>,
}

impl Visits {
    pub fn visit(
        &mut self,
        pane: Option<Place>,
        frames: &HashMap<Place, Place>,
        now: Instant,
    ) -> bool {
        let frame = pane.map(|p| frames.get(&p).copied().unwrap_or(p));
        let changed = self.observe(frame, now);
        if let (Some(pane), Some(frame)) = (pane, frame) {
            self.totals.get_mut(&frame).unwrap().member = (pane != frame).then_some(pane.uid);
        }
        changed
    }

    fn observe(&mut self, place: Option<Place>, now: Instant) -> bool {
        if self.current.map(|(p, _)| p) == place {
            return false;
        }
        if let Some((old, since)) = self.current.take()
            && let Some(tally) = self.totals.get_mut(&old)
        {
            tally.millis = tally
                .millis
                .saturating_add(millis(now.saturating_duration_since(since)));
        }
        if let Some(place) = place {
            self.current = Some((place, now));
            let tally = self.totals.entry(place).or_default();
            tally.count = tally.count.saturating_add(1);
            self.recent.retain(|p| *p != place);
            self.recent.insert(0, place);
            self.recent.truncate(LIMIT);
        }
        if !self.open {
            self.reset_selection();
        }
        true
    }

    pub fn reset_selection(&mut self) {
        self.selected = None;
    }

    pub fn cycle(&mut self, forward: bool) {
        let n = Order::ALL.len();
        self.order = Order::ALL[(self.order as usize + if forward { 1 } else { n - 1 }) % n];
        self.reset_selection();
    }

    fn rank(&self, live: Option<(Place, u64)>) -> Vec<Ranked> {
        let row = |place, tally: Tally| Ranked {
            place,
            count: tally.count,
            millis: tally
                .millis
                .saturating_add(live.filter(|(p, _)| *p == place).map_or(0, |(_, ms)| ms)),
        };
        if self.order == Order::Last {
            return self
                .recent
                .iter()
                .map(|&p| row(p, self.totals[&p]))
                .collect();
        }
        let mut rows: Vec<_> = self.totals.iter().map(|(&p, &t)| row(p, t)).collect();
        let key = |r: &Ranked| {
            let recent = self
                .recent
                .iter()
                .position(|p| *p == r.place)
                .unwrap_or(LIMIT);
            let weight = if self.order == Order::Most {
                r.count
            } else {
                r.millis
            };
            (Reverse(weight), recent, r.place.session, r.place.uid)
        };
        if rows.len() > LIMIT {
            rows.select_nth_unstable_by_key(LIMIT, key);
            rows.truncate(LIMIT);
        }
        rows.sort_by_cached_key(key);
        rows
    }

    fn selection(&self, rows: &[Ranked]) -> usize {
        self.selected
            .and_then(|selected| rows.iter().position(|r| r.place == selected))
            .unwrap_or(0)
    }

    pub fn view(&self, now: Instant) -> (Vec<Ranked>, usize) {
        let live = self
            .current
            .map(|(p, since)| (p, millis(now.saturating_duration_since(since))));
        let rows = self.rank(live);
        let at = self.selection(&rows);
        (rows, at)
    }

    pub fn target(&self, frame: Place) -> Place {
        Place {
            uid: self.totals[&frame].member.unwrap_or(frame.uid),
            ..frame
        }
    }

    pub fn chosen(&self, now: Instant) -> Option<Place> {
        let (rows, index) = self.view(now);
        rows.get(index).map(|r| self.target(r.place))
    }

    pub fn step(&mut self, delta: isize, reorder: bool, now: Instant) {
        if reorder && self.order != Order::Last {
            return;
        }
        let (rows, at) = self.view(now);
        let next = at
            .saturating_add_signed(delta)
            .min(rows.len().saturating_sub(1));
        if reorder && at < self.recent.len() {
            self.recent.swap(at, next);
        }
        let index = if reorder { at } else { next };
        self.selected = rows.get(index).map(|r| r.place);
    }

    /// Coalesce old pane histories after a merge, and follow a surviving leaf
    /// when a frame loses its first pane. Never restart a running visit clock.
    pub fn settle(&mut self, places: &HashSet<Place>, frames: &HashMap<Place, Place>) -> bool {
        let resolve = |p: Place| {
            frames
                .get(&p)
                .copied()
                .or_else(|| places.contains(&p).then_some(p))
        };
        let changed = self.totals.iter().any(|(&p, t)| {
            resolve(p) != Some(p)
                || t.member.is_some_and(|uid| {
                    let member = Place { uid, ..p };
                    !places.contains(&member) || resolve(member) != Some(p)
                })
        });
        if !changed {
            return false;
        }
        let old = std::mem::take(&mut self.totals);
        for (&p, t) in &old {
            if let Some(frame) = resolve(p) {
                let total = self.totals.entry(frame).or_default();
                total.count = total.count.saturating_add(t.count);
                total.millis = total.millis.saturating_add(t.millis);
                if let Some(uid) = t.member
                    && places.contains(&Place { uid, ..p })
                    && resolve(Place { uid, ..p }) == Some(frame)
                {
                    total.member = (uid != frame.uid).then_some(uid);
                }
            }
        }
        let mut seen = HashSet::new();
        self.recent = self
            .recent
            .iter()
            .copied()
            .filter_map(resolve)
            .filter(|p| seen.insert(*p))
            .collect();
        self.selected = self.selected.and_then(resolve);
        self.current = self
            .current
            .and_then(|(p, since)| Some((resolve(p)?, since)));
        true
    }

    pub fn encode(&self) -> KdlNode {
        let ranked = self.rank(None);
        let selected = self.selection(&ranked);
        let mut n = node("visits")
            .option("open", self.open.then_some(true))
            .option("active", (selected > 0).then_some(selected as i128 + 1))
            .option(
                "order",
                (self.order != Order::Last).then_some(self.order.name()),
            );
        let row = |tag, p: Place| {
            let tally = self.totals[&p];
            node(tag)
                .arg(p.uid as i128)
                .prop("session", p.session as i128)
                .option("member", tally.member.map(i128::from))
                .option("count", (tally.count != 1).then_some(tally.count as i128))
                .option(
                    "duration-ms",
                    (tally.millis > 0).then_some(tally.millis as i128),
                )
                .0
        };
        for &p in &self.recent {
            n = n.child(row("place", p));
        }
        let mut older: Vec<_> = self
            .totals
            .keys()
            .copied()
            .filter(|p| !self.recent.contains(p))
            .collect();
        older.sort_by_key(|p| (p.session, p.uid));
        for p in older {
            n = n.child(row("tally", p));
        }
        n.0
    }

    pub fn decode(n: &KdlNode) -> Result<Self, String> {
        check(
            n,
            "visits",
            &["open", "active", "order"],
            &["place", "tally"],
            0,
        )?;
        let open = n
            .get("open")
            .map(|v| v.as_bool().ok_or("visits open must be boolean"))
            .transpose()?
            .unwrap_or(false);
        let selected = n
            .get("active")
            .map(|v| positive(Some(v), "active"))
            .transpose()?
            .unwrap_or(1) as usize
            - 1;
        let order = optional_string(n.get("order"), "visits order")?
            .map(|name| {
                Order::ALL
                    .into_iter()
                    .find(|o| o.name() == name)
                    .ok_or("unknown visit order")
            })
            .transpose()?
            .unwrap_or_default();
        let mut visits = Self {
            open,
            order,
            ..Self::default()
        };
        for row in children(n) {
            let tag = row.name().value();
            check(
                row,
                tag,
                &["session", "member", "count", "duration-ms"],
                &[],
                1,
            )?;
            let member = row
                .get("member")
                .map(|v| positive(Some(v), "member"))
                .transpose()?;
            let p = Place {
                session: positive(row.get("session"), "session")?,
                uid: positive(row.get(0), "placement")?,
            };
            let count = row
                .get("count")
                .map(|v| positive(Some(v), "count"))
                .transpose()?
                .unwrap_or(1);
            let millis = row
                .get("duration-ms")
                .map(|v| {
                    v.as_integer()
                        .and_then(|n| u64::try_from(n).ok())
                        .ok_or("duration-ms must be nonnegative")
                })
                .transpose()?
                .unwrap_or(0);
            if visits
                .totals
                .insert(
                    p,
                    Tally {
                        member,
                        count,
                        millis,
                    },
                )
                .is_some()
            {
                return Err("duplicate visit place".into());
            }
            if tag == "place" && visits.recent.len() < LIMIT {
                visits.recent.push(p);
            }
        }
        if selected > 0 {
            let rows = visits.rank(None);
            visits.selected = rows
                .get(selected.min(rows.len().saturating_sub(1)))
                .map(|r| r.place);
        }
        Ok(visits)
    }
}

fn millis(time: Duration) -> u64 {
    time.as_millis().min(u128::from(u64::MAX)) as u64
}

#[cfg(test)]
mod tests {
    use super::*;
    fn p(uid: u64) -> Place {
        Place { session: 1, uid }
    }

    #[test]
    fn split_focus_keeps_rank_count_and_clock_even_after_reordering_and_collapse() {
        let start = Instant::now();
        let mut visits = Visits::default();
        let mut frames = HashMap::from([(p(1), p(1)), (p(2), p(1))]);
        visits.visit(Some(p(3)), &frames, start);
        visits.visit(Some(p(1)), &frames, start);
        visits.step(1, true, start);
        let later = start + Duration::from_secs(3);
        assert!(!visits.visit(Some(p(2)), &frames, later));
        assert_eq!(visits.recent, [p(3), p(1)]);
        assert_eq!(visits.chosen(later), Some(p(2)));
        let row = visits.view(later).0[1];
        assert_eq!((row.count, row.millis), (1, 3000));
        frames = HashMap::from([(p(1), p(2))]);
        visits.settle(&HashSet::from([p(2), p(3)]), &frames);
        assert!(!visits.visit(Some(p(2)), &frames, later));
        assert_eq!(visits.recent, [p(3), p(2)]);
        assert_eq!(visits.view(later).0[1].millis, 3000);
        frames.insert(p(3), p(2));
        visits.settle(&HashSet::from([p(2), p(3)]), &frames);
        assert_eq!(visits.recent, [p(2)]);
        assert_eq!(visits.view(later).0[0].count, 2);
    }

    #[test]
    fn visits_sort_recency_frequency_and_total_time_independently() {
        let now = Instant::now();
        let time = |s| now + Duration::from_secs(s);
        let mut visits = Visits::default();
        for (pane, sec) in [
            (1, 0),
            (1, 5),
            (2, 9),
            (3, 10),
            (2, 11),
            (3, 12),
            (2, 13),
            (4, 14),
        ] {
            visits.observe(Some(p(pane)), time(sec));
        }
        assert_eq!(visits.chosen(time(14)), Some(p(4)));
        visits.cycle(true);
        assert_eq!(visits.chosen(time(14)), Some(p(2)));
        assert_eq!(visits.view(time(14)).0[0].count, 3);
        visits.cycle(true);
        assert_eq!(visits.chosen(time(14)), Some(p(1)));
        assert_eq!(visits.view(time(14)).0[0].millis, 9000);
        // Current time counts too. Returning adds to previous time.
        visits.observe(Some(p(2)), time(23));
        visits.observe(Some(p(1)), time(31));
        visits.observe(None, time(34));
        assert_eq!(visits.chosen(time(34)), Some(p(1)));
        assert_eq!(visits.view(time(34)).0[0].millis, 12_000);
    }

    #[test]
    fn falling_off_the_twenty_place_stack_does_not_forget_a_tally() {
        let now = Instant::now();
        let mut visits = Visits::default();
        for pane in [1, 2, 1, 2, 1].into_iter().chain(3..=25) {
            visits.observe(Some(p(pane)), now);
        }
        let (rows, _) = visits.view(now);
        assert_eq!(rows.len(), 20);
        assert_eq!(rows[0].place, p(25));
        assert_eq!(rows[19].place, p(6));
        visits.cycle(true);
        assert_eq!(visits.chosen(now), Some(p(1)));
        visits.step(1, false, now);
        let disk = visits.encode().to_string();
        let restored = Visits::decode(&disk.parse().unwrap()).unwrap();
        assert_eq!(restored.encode().to_string(), disk);
        assert_eq!(restored.chosen(now), Some(p(2)));
        assert!(!disk.contains("place 1 session=1"));
        assert!(disk.contains("tally 1 session=1 count=3"));
    }
}
