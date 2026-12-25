//! Places the tables of a diagram: tables that reference others stand to
//! the right of them, and groups that are not connected stay apart.

use std::collections::{BTreeMap, VecDeque};

/// Space between columns of tables, and between tables in a column.
const GAP_X: f32 = 90.0;
const GAP_Y: f32 = 28.0;
/// A column of tables is split once it gets this tall.
const MAX_HEIGHT: f32 = 1600.0;

/// Top-left corners for boxes of the given sizes. Each link goes from a
/// table to the one it references. No two boxes overlap.
pub fn layout(sizes: &[(f32, f32)], links: &[(usize, usize)]) -> Vec<(f32, f32)> {
    let n = sizes.len();
    let mut near: Vec<Vec<usize>> = vec![Vec::new(); n];
    for &(a, b) in links {
        if a != b && a < n && b < n {
            near[a].push(b);
            near[b].push(a);
        }
    }
    let mut out = vec![(0.0, 0.0); n];
    let mut group_of = vec![usize::MAX; n];
    let mut groups: Vec<Vec<usize>> = Vec::new();
    let mut alone = Vec::new();
    for start in 0..n {
        if group_of[start] != usize::MAX {
            continue;
        }
        if near[start].is_empty() {
            alone.push(start);
            continue;
        }
        let g = groups.len();
        let mut members = Vec::new();
        let mut queue = VecDeque::from([start]);
        group_of[start] = g;
        while let Some(t) = queue.pop_front() {
            members.push(t);
            for &o in &near[t] {
                if group_of[o] == usize::MAX {
                    group_of[o] = g;
                    queue.push_back(o);
                }
            }
        }
        groups.push(members);
    }
    groups.sort_by_key(|g| std::cmp::Reverse(g.len()));

    // Groups go in rows, about as wide as the largest one.
    let mut placed: Vec<(Vec<usize>, f32, f32)> = groups
        .iter()
        .map(|g| {
            let (w, h) = place_group(g, sizes, links, &near, &mut out);
            (g.clone(), w, h)
        })
        .collect();
    let area: f32 = placed
        .iter()
        .map(|(_, w, h)| (w + GAP_X) * (h + GAP_Y))
        .sum();
    let widest = placed.iter().map(|p| p.1).fold(0.0, f32::max);
    let max_width = widest.max((area * 1.6).sqrt());
    let (mut x, mut y, mut row) = (0.0f32, 0.0f32, 0.0f32);
    for (members, w, h) in placed.drain(..) {
        if x > 0.0 && x + w > max_width {
            x = 0.0;
            y += row + GAP_Y * 2.0;
            row = 0.0;
        }
        for t in members {
            out[t].0 += x;
            out[t].1 += y;
        }
        x += w + GAP_X;
        row = row.max(h);
    }
    if row > 0.0 {
        y += row + GAP_Y * 2.0;
    }

    // Tables without any link: a grid below, in rows.
    let total: f32 = alone
        .iter()
        .map(|&t| (sizes[t].0 + 40.0) * (sizes[t].1 + GAP_Y))
        .sum();
    let max_width = max_width.max((total * 1.6).sqrt());
    let (mut x, mut row) = (0.0f32, 0.0f32);
    for t in alone {
        let (w, h) = sizes[t];
        if x > 0.0 && x + w > max_width {
            x = 0.0;
            y += row + GAP_Y;
            row = 0.0;
        }
        out[t] = (x, y);
        x += w + 40.0;
        row = row.max(h);
    }
    out
}

/// Places one connected group from (0, 0) and returns its size.
fn place_group(
    members: &[usize],
    sizes: &[(f32, f32)],
    links: &[(usize, usize)],
    near: &[Vec<usize>],
    out: &mut [(f32, f32)],
) -> (f32, f32) {
    // A table stands one column right of the furthest it references. Links
    // in a circle stop counting after as many rounds as there are tables.
    let mut level: BTreeMap<usize, usize> = members.iter().map(|&t| (t, 0)).collect();
    let inside: Vec<(usize, usize)> = links
        .iter()
        .copied()
        .filter(|(a, b)| a != b && level.contains_key(a) && level.contains_key(b))
        .collect();
    let on_circle = circles(members, &inside);
    for _ in 0..members.len() {
        let mut moved = false;
        for &(a, b) in &inside {
            if on_circle.get(&a) == on_circle.get(&b) && on_circle.contains_key(&a) {
                continue;
            }
            if level[&a] < level[&b] + 1 {
                level.insert(a, level[&b] + 1);
                moved = true;
            }
        }
        if !moved {
            break;
        }
    }
    let depth = level.values().max().map_or(0, |m| m + 1);
    let mut columns: Vec<Vec<usize>> = vec![Vec::new(); depth];
    for &t in members {
        columns[level[&t]].push(t);
    }
    columns.retain(|c| !c.is_empty());

    // Put each table near the ones it is linked with: a few sweeps of
    // sorting every column by the average place of its neighbours.
    let mut place: BTreeMap<usize, f32> = BTreeMap::new();
    for c in &columns {
        for (i, &t) in c.iter().enumerate() {
            place.insert(t, i as f32 / c.len() as f32);
        }
    }
    for _ in 0..6 {
        for c in &mut columns {
            let score = |t: &usize| {
                let v: Vec<f32> = near[*t]
                    .iter()
                    .filter_map(|o| place.get(o).copied())
                    .collect();
                v.iter().sum::<f32>() / v.len().max(1) as f32
            };
            c.sort_by(|a, b| score(a).total_cmp(&score(b)).then(a.cmp(b)));
            for (i, &t) in c.iter().enumerate() {
                place.insert(t, i as f32 / c.len() as f32);
            }
        }
    }

    // Very tall columns become several side by side.
    let mut stacks: Vec<Vec<usize>> = Vec::new();
    for c in columns {
        let mut stack = Vec::new();
        let mut h = 0.0;
        for t in c {
            if !stack.is_empty() && h + sizes[t].1 > MAX_HEIGHT {
                stacks.push(std::mem::take(&mut stack));
                h = 0.0;
            }
            h += sizes[t].1 + GAP_Y;
            stack.push(t);
        }
        stacks.push(stack);
    }
    let height =
        |s: &Vec<usize>| s.iter().map(|&t| sizes[t].1).sum::<f32>() + GAP_Y * (s.len() - 1) as f32;
    let tallest = stacks.iter().map(&height).fold(0.0, f32::max);
    let mut x = 0.0;
    for s in &stacks {
        let mut y = (tallest - height(s)) / 2.0;
        for &t in s {
            out[t] = (x, y);
            y += sizes[t].1 + GAP_Y;
        }
        x += s.iter().map(|&t| sizes[t].0).fold(0.0, f32::max) + GAP_X;
    }
    (x - GAP_X, tallest)
}

/// For every table that references itself through others, the lowest table
/// of its circle.
fn circles(members: &[usize], links: &[(usize, usize)]) -> BTreeMap<usize, usize> {
    let mut next: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
    let mut prev: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
    for &(a, b) in links {
        next.entry(a).or_default().push(b);
        prev.entry(b).or_default().push(a);
    }
    let reach = |start: usize, to: &BTreeMap<usize, Vec<usize>>| {
        let mut seen = std::collections::BTreeSet::from([start]);
        let mut stack = vec![start];
        while let Some(t) = stack.pop() {
            for &o in to.get(&t).into_iter().flatten() {
                if seen.insert(o) {
                    stack.push(o);
                }
            }
        }
        seen
    };
    let mut out = BTreeMap::new();
    for &t in members {
        if out.contains_key(&t) || !next.contains_key(&t) || !prev.contains_key(&t) {
            continue;
        }
        let both: Vec<usize> = reach(t, &next)
            .intersection(&reach(t, &prev))
            .copied()
            .collect();
        if both.len() > 1 {
            for o in &both {
                out.insert(*o, both[0]);
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn check(sizes: &[(f32, f32)], links: &[(usize, usize)]) -> Vec<(f32, f32)> {
        let at = layout(sizes, links);
        assert_eq!(at.len(), sizes.len());
        for i in 0..at.len() {
            assert!(at[i].0 >= 0.0 && at[i].1 >= 0.0);
            for j in 0..i {
                let apart = at[i].0 + sizes[i].0 <= at[j].0
                    || at[j].0 + sizes[j].0 <= at[i].0
                    || at[i].1 + sizes[i].1 <= at[j].1
                    || at[j].1 + sizes[j].1 <= at[i].1;
                assert!(apart, "{i} and {j} overlap: {:?} {:?}", at[i], at[j]);
            }
        }
        at
    }

    #[test]
    fn references_stand_left() {
        // lines -> orders -> people, lines -> products
        let at = check(&[(200.0, 100.0); 5], &[(0, 1), (1, 2), (0, 3), (2, 2)]);
        assert!(at[2].0 < at[1].0 && at[1].0 < at[0].0);
        assert!(at[3].0 < at[0].0);
        // The table on its own is below the rest.
        assert!((0..4).all(|i| at[4].1 > at[i].1));
    }

    #[test]
    fn circles_and_nothing() {
        assert!(check(&[], &[]).is_empty());
        check(&[(100.0, 50.0); 4], &[(0, 1), (1, 2), (2, 0), (3, 0)]);
        check(&[(100.0, 50.0); 2], &[(0, 1), (1, 0), (0, 0)]);
    }

    #[test]
    fn many_tables() {
        let sizes: Vec<(f32, f32)> = (0..400)
            .map(|i| (150.0 + (i % 7) as f32 * 20.0, 60.0 + (i % 11) as f32 * 30.0))
            .collect();
        // A hub, a chain and some pairs.
        let mut links: Vec<(usize, usize)> = (1..120).map(|i| (i, 0)).collect();
        links.extend((121..160).map(|i| (i, i - 1)));
        links.extend((200..260).step_by(2).map(|i| (i, i + 1)));
        let started = std::time::Instant::now();
        let at = check(&sizes, &links);
        assert!(started.elapsed().as_secs() < 5);
        let wide = at.iter().map(|p| p.0).fold(0.0, f32::max);
        let tall = at.iter().map(|p| p.1).fold(0.0, f32::max);
        assert!(wide < 20_000.0 && tall < 20_000.0, "{wide} x {tall}");
    }
}
