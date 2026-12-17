//! Reads the last frame of `docs/assets/fusor-startup.svg` back into terminal rows.
//!
//! The picture draws the wordmark's block and double-line characters as rectangles, so
//! that they join as they do in a terminal, and everything else as text. Both are read
//! here cell by cell: no second copy of the banner sits in the picture to drift from
//! what is drawn. Shared by the banner's unit test and the terminal rig.

pub const WIDTH: u16 = 76;
const HEIGHT: usize = 22;

/// The generator writes at most two decimal places. Work in hundredths of an
/// SVG unit so clipping a run at a cell boundary leaves no rounding slivers.
const W: usize = 840;
const H: usize = 1700;
const ORIGIN: (usize, usize) = (4080, 4800);
const BASE: usize = 1300;
const OVERLAP: usize = 30;

/// The elements that stay when the animation ends (class `z`), one per line.
fn resting<'a>(svg: &'a str, tag: &'a str) -> impl Iterator<Item = &'a str> {
    let open = format!("<{tag} class=\"");
    svg.lines().filter_map(move |line| {
        let (class, rest) = line.strip_prefix(open.as_str())?.split_once('"')?;
        class.split(' ').any(|name| name == "z").then_some(rest)
    })
}

fn number(text: &str) -> usize {
    let (whole, fraction) = text.split_once('.').unwrap_or((text, ""));
    assert!(fraction.len() <= 2, "unexpected precision: {text}");
    format!("{whole}{fraction:0<2}")
        .parse()
        .unwrap_or_else(|_| panic!("not a number: {text:?}"))
}

/// Which row or column `at` starts, exactly.
fn index(at: usize, origin: usize, step: usize) -> usize {
    assert!(
        at >= origin && (at - origin).is_multiple_of(step),
        "{at} is not on the grid"
    );
    (at - origin) / step
}

fn put(rows: &mut Vec<Vec<char>>, row: usize, col: usize, ch: char) {
    assert!(
        row < HEIGHT && col < usize::from(WIDTH),
        "row {row}, column {col} falls outside the picture"
    );
    if rows.len() <= row {
        rows.resize(row + 1, Vec::new());
    }
    if rows[row].len() <= col {
        rows[row].resize(col + 1, ' ');
    }
    assert_eq!(
        rows[row][col], ' ',
        "row {row}, column {col} is drawn twice"
    );
    rows[row][col] = ch;
}

/// `[left, top, right, bottom]` relative to one cell.
type Stroke = [usize; 4];

fn drawn(row: usize, col: usize, strokes: &mut [Stroke]) -> char {
    // The two strokes are 1.1 wide, centred 1.5 either side of the cell centre.
    const X: [(usize, usize); 2] = [(215, 325), (515, 625)];
    const Y: [(usize, usize); 2] = [(645, 755), (945, 1055)];
    // Compare every rectangle, including duplicates, in any drawing order.
    strokes.sort_unstable();
    if strokes == [[0, 0, W, H]] {
        return '█';
    }
    if strokes == X.map(|(l, r)| [l, 0, r, H]) {
        return '║';
    }
    if strokes == Y.map(|(t, b)| [0, t, W, b]) {
        return '═';
    }
    // Each elbow of ╔ has a horizontal and a vertical arm. Reflect both
    // arms together to get the other corners.
    let elbow = |i: usize| {
        let (l, r) = X[i];
        let (t, b) = Y[i];
        [[l, t, r, H], [l, t, W, b]]
    };
    let [outer, inner] = [elbow(0), elbow(1)];
    for ch in ['╔', '╗', '╚', '╝'] {
        let mut corner = [outer[0], outer[1], inner[0], inner[1]];
        for [l, t, r, b] in &mut corner {
            if matches!(ch, '╗' | '╝') {
                (*l, *r) = (W - *r, W - *l);
            }
            if matches!(ch, '╚' | '╝') {
                (*t, *b) = (H - *b, H - *t);
            }
        }
        corner.sort_unstable();
        if strokes == corner {
            return ch;
        }
    }
    panic!("invalid strokes at row {row}, column {col}: {strokes:?}");
}

/// The picture's last frame as rows of text, top row first, without trailing spaces.
pub fn resting_rows(svg: &str) -> Vec<String> {
    let mut rows: Vec<Vec<char>> = Vec::new();

    // Text: one element per row, each `tspan` saying where its first character sits.
    for rest in resting(svg, "text") {
        let (y, markup) = rest
            .strip_prefix(" y=\"")
            .and_then(|rest| rest.split_once("\">"))
            .expect("a row of text starts with its baseline");
        let row = index(number(y), ORIGIN.1 + BASE, H);
        let markup = markup.strip_suffix("</text>").unwrap();
        let mut col = 0;
        let mut rest = markup;
        while !rest.is_empty() {
            if let Some(tag) = rest.strip_prefix('<') {
                let (tag, after) = tag.split_once('>').unwrap();
                if let Some(attrs) = tag.strip_prefix("tspan x=\"") {
                    let x = number(attrs.split_once('"').unwrap().0);
                    assert_eq!(index(x, ORIGIN.0, W), col, "a run out of place: {tag}");
                } else {
                    assert_eq!(tag, "/tspan");
                }
                rest = after;
                continue;
            }
            let (ch, after) = match rest.strip_prefix('&') {
                Some(entity) => {
                    let (name, after) = entity.split_once(';').unwrap();
                    let ch = match name {
                        "amp" => '&',
                        "lt" => '<',
                        "gt" => '>',
                        _ => panic!("&{name};"),
                    };
                    (ch, after)
                }
                None => {
                    let ch = rest.chars().next().unwrap();
                    (ch, &rest[ch.len_utf8()..])
                }
            };
            if ch != ' ' {
                put(&mut rows, row, col, ch);
            }
            col += 1;
            rest = after;
        }
    }

    // Rectangles: every sub-path is `M x y h width v height h -width z`.
    let mut cells = std::collections::BTreeMap::new();
    for rest in resting(svg, "path") {
        let (_, d) = rest.split_once(" d=\"").expect("a path has its outline");
        let d = d.strip_suffix("\"/>").unwrap();
        for sub in d.split('M').skip(1) {
            let (xy, sub) = sub.split_once('h').unwrap();
            let (x, y) = xy.split_once(' ').unwrap();
            let (w, sub) = sub.split_once('v').unwrap();
            let (h, back) = sub.split_once('h').unwrap();
            assert_eq!(back, format!("-{w}z"), "not a rectangle: M{xy}");
            let (x, y) = (number(x), number(y));
            assert!(x >= ORIGIN.0 && y >= ORIGIN.1, "before the grid: M{xy}");
            let (x, y) = (x - ORIGIN.0, y - ORIGIN.1);
            let (mut w, mut h) = (number(w), number(h));
            assert!(w > 0 && h > 0, "empty rectangle: M{xy}");
            // Only full blocks extend 0.3 units past their right and bottom
            // edges to hide seams. Thin strokes must never be discarded.
            if h == H + OVERLAP && w > W && w % W == OVERLAP {
                w -= OVERLAP;
                h -= OVERLAP;
            }
            assert!(
                x.saturating_add(w) <= usize::from(WIDTH) * W && y.saturating_add(h) <= HEIGHT * H,
                "outside the picture: M{xy}"
            );
            // The generator joins adjacent runs. Clip each to the cells it spans.
            for row in y / H..(y + h).div_ceil(H) {
                for col in x / W..(x + w).div_ceil(W) {
                    let (left, top) = (col * W, row * H);
                    cells.entry((row, col)).or_insert_with(Vec::new).push([
                        x.saturating_sub(left),
                        y.saturating_sub(top),
                        (x + w - left).min(W),
                        (y + h - top).min(H),
                    ]);
                }
            }
        }
    }
    for ((row, col), mut strokes) in cells {
        put(&mut rows, row, col, drawn(row, col, &mut strokes));
    }

    rows.into_iter()
        .map(|row| row.into_iter().collect::<String>())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::resting_rows;

    // One cell at the picture's origin. Each M starts a separate rectangle.
    const VERTICAL: &str = "M42.95 48h1.1v17h-1.1zM45.95 48h1.1v17h-1.1z";
    const CORNER: &str = concat!(
        "M42.95 54.45h6.25v1.1h-6.25zM42.95 54.45h1.1v10.55h-1.1z",
        "M45.95 57.45h3.25v1.1h-3.25zM45.95 57.45h1.1v7.55h-1.1z",
    );

    fn read(path: &str) -> Vec<String> {
        resting_rows(&format!(r#"<path class="z" d="{path}"/>"#))
    }

    #[test]
    fn intact_double_lines_are_read_back() {
        assert_eq!(read(VERTICAL), ["║"]);
        assert_eq!(read(CORNER), ["╔"]);
    }

    #[test]
    #[should_panic(expected = "invalid strokes")]
    fn rejects_a_missing_vertical_stroke() {
        read(&VERTICAL.replace("M45.95 48h1.1v17h-1.1z", ""));
    }

    #[test]
    #[should_panic(expected = "invalid strokes")]
    fn rejects_a_missing_inner_corner_stroke() {
        read(&CORNER.replace("M45.95 57.45h1.1v7.55h-1.1z", ""));
    }

    #[test]
    #[should_panic(expected = "invalid strokes")]
    fn rejects_an_extra_thin_rectangle() {
        read(&format!("{VERTICAL}M44.9 50h0.2v3h-0.2z"));
    }

    #[test]
    #[should_panic(expected = "invalid strokes")]
    fn rejects_a_misplaced_vertical_stroke() {
        read(&VERTICAL.replace("45.95", "45.85"));
    }
}
