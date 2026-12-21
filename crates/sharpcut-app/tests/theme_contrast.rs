use std::collections::HashMap;

type Pair = ([u8; 3], [u8; 3]);

/// Name to [red, blue/green] (dark, light).
fn parse_theme() -> HashMap<String, [Pair; 2]> {
    let src =
        std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/ui/theme.slint")).unwrap();
    let mut out = HashMap::new();
    let pair = |s: &str| {
        let (d, l) = s.trim().split_once(" : ").unwrap();
        (hex(d), hex(l))
    };
    for line in src.lines() {
        let line = line.trim();
        let Some(rest) = line.strip_prefix("out property <color> ") else {
            continue;
        };
        let rest = rest.trim_end_matches(';');
        if let Some((name, expr)) = rest.split_once(": red ? (dark ? ") {
            let (red, other) = expr.split_once(") : (dark ? ").unwrap();
            let other = other.trim_end_matches(')');
            out.insert(name.to_string(), [pair(red), pair(other)]);
        } else if let Some((name, expr)) = rest.split_once(": dark ? ") {
            let p = pair(expr);
            out.insert(name.to_string(), [p, p]);
        } else if let Some((name, c)) = rest.split_once(": #") {
            let c = hex(c);
            out.insert(name.to_string(), [(c, c), (c, c)]);
        }
    }
    out
}

fn hex(s: &str) -> [u8; 3] {
    let s = s.trim().trim_start_matches('#');
    let v = |i: usize| u8::from_str_radix(&s[i..i + 2], 16).unwrap();
    [v(0), v(2), v(4)]
}

fn luminance(c: [u8; 3]) -> f64 {
    let f = |v: u8| {
        let v = v as f64 / 255.0;
        if v <= 0.03928 {
            v / 12.92
        } else {
            ((v + 0.055) / 1.055).powf(2.4)
        }
    };
    0.2126 * f(c[0]) + 0.7152 * f(c[1]) + 0.0722 * f(c[2])
}

fn ratio(a: [u8; 3], b: [u8; 3]) -> f64 {
    let (la, lb) = (luminance(a), luminance(b));
    (la.max(lb) + 0.05) / (la.min(lb) + 0.05)
}

#[test]
fn theme_colour_pairs_meet_wcag_aa() {
    let t = parse_theme();
    assert!(t.len() > 30, "theme parse found only {} colours", t.len());
    let body = 4.5;
    let ui = 3.0;
    let mut pairs: Vec<(&str, &str, f64)> = vec![];
    for bg in [
        "bg-0",
        "bg-1",
        "bg-2",
        "bg-3",
        "surface-hover",
        "surface-pressed",
        "video-empty-bg",
    ] {
        pairs.push(("text-primary", bg, body));
        pairs.push(("text-secondary", bg, body));
    }
    for bg in ["bg-0", "bg-1", "bg-2", "bg-3"] {
        pairs.push(("accent-text", bg, body));
        for fg in ["danger", "warning", "success", "info"] {
            pairs.push((fg, bg, body));
        }
        pairs.push(("accent", bg, ui));
        pairs.push(("focus-ring", bg, ui));
        pairs.push(("playhead", bg, ui));
    }
    for bg in ["bg-0", "bg-1", "lane-video", "lane-audio", "lane-segments"] {
        pairs.push(("playhead", bg, ui));
    }
    pairs.push(("playhead", "video-bg", ui));
    for bg in ["accent", "accent-hover", "accent-pressed"] {
        pairs.push(("on-accent", bg, body));
    }
    for bg in ["danger", "danger-hover", "danger-pressed"] {
        pairs.push(("on-danger", bg, body));
    }
    let mut failures = vec![];
    for (scheme, si) in [("red", 0), ("blue-green", 1)] {
        for (mode, idx) in [("dark", 0), ("light", 1)] {
            for (fg, bg, min) in &pairs {
                let pick = |n: &str| {
                    let c = &t.get(n).unwrap_or_else(|| panic!("missing colour {n}"))[si];
                    if idx == 0 { c.0 } else { c.1 }
                };
                let r = ratio(pick(fg), pick(bg));
                if r < *min {
                    failures.push(format!("{scheme} {mode}: {fg} on {bg} = {r:.2} (< {min})"));
                }
            }
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

#[test]
fn red_scheme_keeps_danger_and_accent_distinct() {
    let t = parse_theme();
    for idx in [0, 1] {
        let pick = |n: &str| {
            let c = &t[n][0];
            if idx == 0 { c.0 } else { c.1 }
        };
        let (a, d) = (pick("accent"), pick("danger"));
        let hue = |c: [u8; 3]| {
            let (r, g, b) = (c[0] as f64, c[1] as f64, c[2] as f64);
            let (mx, mn) = (r.max(g).max(b), r.min(g).min(b));
            let h = if mx == r {
                (g - b) / (mx - mn)
            } else if mx == g {
                2.0 + (b - r) / (mx - mn)
            } else {
                4.0 + (r - g) / (mx - mn)
            };
            (h * 60.0 + 360.0) % 360.0
        };
        let gap = (hue(a) - hue(d)).abs();
        assert!(
            gap.min(360.0 - gap) >= 15.0,
            "accent and danger hues too close"
        );
    }
}

#[test]
fn selected_segment_outline_stands_out_on_every_segment_colour() {
    let t = parse_theme();
    let src =
        std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/ui/theme.slint")).unwrap();
    let (_, list) = src.split_once("return [").unwrap();
    let colors: Vec<[u8; 3]> = list
        .split_once(']')
        .unwrap()
        .0
        .split(',')
        .map(str::trim)
        .filter(|c| !c.is_empty())
        .map(hex)
        .collect();
    assert_eq!(colors.len(), 8);
    for si in [0, 1] {
        for idx in [0, 1] {
            let pick = |n: &str| {
                let c = &t[n][si];
                if idx == 0 { c.0 } else { c.1 }
            };
            let (edge, lane) = (pick("segment-selected"), pick("lane-segments"));
            assert!(ratio(edge, lane) >= 3.0, "scheme {si} mode {idx}: lane");
            for c in &colors {
                // The selected block's fill: the segment colour at half strength on the lane.
                let fill = std::array::from_fn(|i| ((c[i] as u16 + lane[i] as u16) / 2) as u8);
                let r = ratio(edge, fill);
                assert!(r >= 3.0, "scheme {si} mode {idx}: {c:?} fill = {r:.2}");
            }
        }
    }
}
