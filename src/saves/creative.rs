//! Formats written by CostaCriacaoMissoes23 and CostaCorridasCriadas23.
//! Allow only the game schema, not arbitrary text from the preferences store.
pub(super) const RACES: &str = "CostaCorridasCriadas23-v1";
pub(super) const MAX_RACE_TRANSACTION: u64 = 40 + 4 + 4 * (2 + 12 * 24);

pub(super) fn mission(text: &str) -> bool {
    if text.is_empty() { return true; }
    if text.len() > 1100 { return false; }
    let mut blocks = text.split('|');
    if blocks.next() != Some("M23") || !matches!(blocks.next(), Some("0" | "60" | "120" | "180" | "300" | "600")) {
        return false;
    }
    let mut points = [(0f32, 0f32); 12];
    for (i, block) in blocks.enumerate() {
        if i == points.len() { return false; }
        let mut fields = block.split(',');
        if !matches!(fields.next(), Some("0" | "1")) { return false; }
        let parsed = [fields.next(), fields.next(), fields.next()].map(|v| v.and_then(|f| f.parse::<f32>().ok()));
        let [Some(x), Some(y), Some(z)] = parsed else { return false };
        if fields.next().is_some() || !(-5000.0..=5000.0).contains(&x)
            || !(-12.0..=360.0).contains(&y) || !(-5000.0..=5000.0).contains(&z)
            || points[..i].iter().any(|&(a, b)| (a-x)*(a-x) + (b-z)*(b-z) < 36.0)
        {
            return false;
        }
        points[i] = (x, z);
    }
    true
}

pub(super) fn races(mut payload: &[u8]) -> bool {
    let Some(rest) = payload.strip_prefix(&1i32.to_le_bytes()) else { return false };
    payload = rest;
    for _ in 0..4 {
        let [laps, count, rest @ ..] = payload else { return false };
        if !(1..=5).contains(laps) || *count > 24 { return false; }
        let size = usize::from(*count) * 12;
        let Some((current, following)) = rest.split_at_checked(size) else { return false };
        let mut points = [(0f32, 0f32); 24];
        for (i, bytes) in current.chunks_exact(12).enumerate() {
            let xyz = |j| f32::from_le_bytes(bytes[j..j+4].try_into().unwrap());
            let (x, y, z) = (xyz(0), xyz(4), xyz(8));
            if !(-180.0..=145.0).contains(&x) || !(-2.0..=30.0).contains(&y)
                || !(-82.0..=835.0).contains(&z)
                || points[..i].iter().any(|&(a, b)| (a-x)*(a-x) + (b-z)*(b-z) < 144.0)
            {
                return false;
            }
            points[i] = (x, z);
        }
        payload = following;
    }
    payload.is_empty()
}
