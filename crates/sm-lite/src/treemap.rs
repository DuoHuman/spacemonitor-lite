// Synced from the SpaceMonitor app's design kit; local changes may be overwritten by the next sync.
//! Squarified treemap layout (Bruls, Huizing, van Wijk 2000). Pure geometry: the UI paints
//! the rectangles it returns. Areas are exactly proportional to the values.

/// `[x, y, width, height]`.
pub type Rect = [f32; 4];

/// Lays out `values` (any order; zero values get an empty rectangle) inside `bounds`.
/// Returns one rectangle per value, in the order given.
pub fn squarify(values: &[u64], bounds: Rect) -> Vec<Rect> {
    let mut out = vec![[bounds[0], bounds[1], 0.0, 0.0]; values.len()];
    let total: f64 = values.iter().map(|v| *v as f64).sum();
    let [x, y, w, h] = bounds.map(|v| v as f64);
    if total <= 0.0 || w <= 0.0 || h <= 0.0 {
        return out;
    }
    // Largest first gives the best aspect ratios.
    let mut order: Vec<usize> = (0..values.len()).filter(|i| values[*i] > 0).collect();
    order.sort_by(|a, b| values[*b].cmp(&values[*a]));
    let scale = w * h / total;
    let areas: Vec<f64> = order.iter().map(|i| values[*i] as f64 * scale).collect();

    let (mut x, mut y, mut w, mut h) = (x, y, w, h);
    let mut i = 0;
    while i < areas.len() {
        let short = w.min(h);
        let mut end = i + 1;
        let mut best = worst(&areas[i..end], short);
        while end < areas.len() {
            let next = worst(&areas[i..end + 1], short);
            if next > best {
                break;
            }
            best = next;
            end += 1;
        }
        let sum: f64 = areas[i..end].iter().sum();
        if w >= h {
            // A column on the left.
            let cw = if h > 0.0 { sum / h } else { 0.0 };
            let mut yy = y;
            for (k, a) in areas[i..end].iter().enumerate() {
                let hh = if cw > 0.0 { a / cw } else { 0.0 };
                out[order[i + k]] = [x as f32, yy as f32, cw as f32, hh as f32];
                yy += hh;
            }
            x += cw;
            w -= cw;
        } else {
            // A row on top.
            let rh = if w > 0.0 { sum / w } else { 0.0 };
            let mut xx = x;
            for (k, a) in areas[i..end].iter().enumerate() {
                let ww = if rh > 0.0 { a / rh } else { 0.0 };
                out[order[i + k]] = [xx as f32, y as f32, ww as f32, rh as f32];
                xx += ww;
            }
            y += rh;
            h -= rh;
        }
        i = end;
    }
    out
}

/// Worst aspect ratio of a row of `areas` laid along a side of length `side`.
fn worst(areas: &[f64], side: f64) -> f64 {
    let sum: f64 = areas.iter().sum();
    let (mut max, mut min) = (f64::MIN, f64::MAX);
    for a in areas {
        max = max.max(*a);
        min = min.min(*a);
    }
    if sum <= 0.0 || min <= 0.0 || side <= 0.0 {
        return f64::MAX;
    }
    let s2 = side * side;
    let sum2 = sum * sum;
    (s2 * max / sum2).max(sum2 / (s2 * min))
}

/// Folded remainder: (total value, number of items).
pub type Other = (u64, usize);

/// Keeps the `max` largest items and folds the rest into one "other" item (value, count),
/// so a treemap never draws thousands of slivers. Returns `(kept, other)`.
pub fn top_with_other<T: Clone>(items: &[(T, u64)], max: usize) -> (Vec<(T, u64)>, Option<Other>) {
    let mut v: Vec<(T, u64)> = items.iter().filter(|(_, s)| *s > 0).cloned().collect();
    v.sort_by(|a, b| b.1.cmp(&a.1));
    if v.len() <= max {
        return (v, None);
    }
    let rest = v.split_off(max);
    let sum = rest.iter().map(|(_, s)| *s).sum();
    (v, Some((sum, rest.len())))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn area(r: &Rect) -> f64 {
        r[2] as f64 * r[3] as f64
    }

    #[test]
    fn areas_are_proportional_and_fill_the_bounds() {
        let v = [600u64, 300, 50, 50, 0];
        let r = squarify(&v, [10.0, 20.0, 400.0, 250.0]);
        assert_eq!(r.len(), 5);
        let total = 400.0 * 250.0;
        for (i, x) in v.iter().enumerate() {
            let want = *x as f64 / 1000.0 * total;
            assert!((area(&r[i]) - want).abs() < 1.0, "item {i}: {} vs {want}", area(&r[i]));
        }
        assert_eq!(area(&r[4]), 0.0);
        // Inside the bounds.
        for x in &r[..4] {
            assert!(x[0] >= 9.99 && x[1] >= 19.99 && x[0] + x[2] <= 410.01 && x[1] + x[3] <= 270.01, "{x:?}");
        }
    }

    #[test]
    fn rectangles_do_not_overlap() {
        let v = [5u64, 9, 1, 30, 7, 7, 2, 15];
        let r = squarify(&v, [0.0, 0.0, 300.0, 200.0]);
        for i in 0..r.len() {
            for j in i + 1..r.len() {
                let (a, b) = (r[i], r[j]);
                let ox = (a[0] + a[2]).min(b[0] + b[2]) - a[0].max(b[0]);
                let oy = (a[1] + a[3]).min(b[1] + b[3]) - a[1].max(b[1]);
                assert!(ox <= 0.01 || oy <= 0.01, "{i} and {j} overlap");
            }
        }
    }

    #[test]
    fn aspect_ratios_stay_reasonable() {
        let v = [100u64; 16];
        let r = squarify(&v, [0.0, 0.0, 400.0, 400.0]);
        for x in r {
            let ratio = (x[2] / x[3]).max(x[3] / x[2]);
            assert!(ratio < 2.01, "{ratio}");
        }
    }

    #[test]
    fn empty_and_degenerate_inputs() {
        assert!(squarify(&[], [0.0, 0.0, 10.0, 10.0]).is_empty());
        assert_eq!(squarify(&[0, 0], [0.0, 0.0, 10.0, 10.0])[0][2], 0.0);
        assert_eq!(squarify(&[5], [0.0, 0.0, 0.0, 10.0])[0][2], 0.0);
    }

    #[test]
    fn other_bucket_keeps_the_total() {
        let items: Vec<(u32, u64)> = (1..=10).map(|i| (i, i as u64)).collect();
        let (kept, other) = top_with_other(&items, 3);
        assert_eq!(kept.iter().map(|k| k.0).collect::<Vec<_>>(), vec![10, 9, 8]);
        assert_eq!(other, Some((28, 7)));
        assert_eq!(top_with_other(&items, 20).1, None);
    }
}
