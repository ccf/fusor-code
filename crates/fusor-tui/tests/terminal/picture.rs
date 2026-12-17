//! Reads the last frame of `docs/assets/fusor-startup.svg` back into terminal rows.
//!
//! The picture draws the wordmark's block and double-line characters as rectangles, so
//! that they join as they do in a terminal, and everything else as text. Both are read
//! here cell by cell: no second copy of the banner sits in the picture to drift from
//! what is drawn. Shared by the banner's unit test and the terminal rig.

pub const WIDTH: u16 = 76;
const HEIGHT: usize = 22;

/// The picture's grid: the width and height of one cell, and the top left corner of
/// row 0, column 0. A row's text sits on a baseline `BASE` below the row's top.
const CELL: (f64, f64) = (8.4, 17.0);
const ORIGIN: (f64, f64) = (40.8, 48.0);
const BASE: f64 = 13.0;
/// A rectangle counts in a cell only when more than this much of it is inside, and it
/// reaches an edge when it ends within this much of it.
const SLACK: f64 = 0.5;

/// The elements that stay when the animation ends (class `z`), one per line.
fn resting<'a>(svg: &'a str, tag: &'a str) -> impl Iterator<Item = &'a str> {
    let open = format!("<{tag} class=\"");
    svg.lines().filter_map(move |line| {
        let (class, rest) = line.strip_prefix(open.as_str())?.split_once('"')?;
        class.split(' ').any(|name| name == "z").then_some(rest)
    })
}

fn number(text: &str) -> f64 {
    text.parse()
        .unwrap_or_else(|_| panic!("not a number: {text:?}"))
}

/// Which row or column `at` starts, exactly.
fn index(at: f64, origin: f64, step: f64) -> usize {
    let n = ((at - origin) / step).round();
    assert!(
        n >= 0.0 && ((at - origin) - n * step).abs() < 0.05,
        "{at} is not on the grid"
    );
    n as usize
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

/// The character a cell's rectangles draw: a full cell is a block, and a double line
/// is named by the edges of the cell it reaches.
fn drawn(full: bool, top: bool, bottom: bool, left: bool, right: bool) -> char {
    match (full, top, bottom, left, right) {
        (true, ..) => '█',
        (_, true, true, false, false) => '║',
        (_, false, false, true, true) => '═',
        (_, false, true, false, true) => '╔',
        (_, false, true, true, false) => '╗',
        (_, true, false, false, true) => '╚',
        (_, true, false, true, false) => '╝',
        edges => panic!("rectangles that draw no banner character: {edges:?}"),
    }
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
        let row = index(number(y) - BASE, ORIGIN.1, CELL.1);
        let markup = markup.strip_suffix("</text>").unwrap();
        let mut col = 0;
        let mut rest = markup;
        while !rest.is_empty() {
            if let Some(tag) = rest.strip_prefix('<') {
                let (tag, after) = tag.split_once('>').unwrap();
                if let Some(attrs) = tag.strip_prefix("tspan x=\"") {
                    let x = number(attrs.split_once('"').unwrap().0);
                    assert_eq!(index(x, ORIGIN.0, CELL.0), col, "a run out of place: {tag}");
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
    let mut rects = Vec::new();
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
            rects.push((x, y, x + number(w), y + number(h)));
        }
    }
    let mut cells = std::collections::BTreeMap::new();
    for (x0, y0, x1, y1) in rects {
        assert!(x0 >= ORIGIN.0 - 0.05 && y0 >= ORIGIN.1 - 0.05);
        let first = (
            ((x0 - ORIGIN.0) / CELL.0) as usize,
            ((y0 - ORIGIN.1) / CELL.1) as usize,
        );
        for row in first.1.. {
            let top = ORIGIN.1 + row as f64 * CELL.1;
            if top >= y1 {
                break;
            }
            for col in first.0.. {
                let left = ORIGIN.0 + col as f64 * CELL.0;
                if left >= x1 {
                    break;
                }
                // The part of the rectangle inside this cell.
                let (l, r) = (x0.max(left), x1.min(left + CELL.0));
                let (t, b) = (y0.max(top), y1.min(top + CELL.1));
                if r - l <= SLACK || b - t <= SLACK {
                    continue;
                }
                let edges = [
                    t <= top + SLACK,
                    b >= top + CELL.1 - SLACK,
                    l <= left + SLACK,
                    r >= left + CELL.0 - SLACK,
                ];
                // A block is one rectangle over the whole cell, with nothing else in it.
                let full = edges.iter().all(|&e| e);
                let cell: &mut (u32, u32, [bool; 4]) = cells.entry((row, col)).or_default();
                if full {
                    cell.0 += 1;
                } else {
                    cell.1 += 1;
                    for (seen, edge) in cell.2.iter_mut().zip(edges) {
                        *seen |= edge;
                    }
                }
            }
        }
    }
    for ((row, col), (blocks, lines, [top, bottom, left, right])) in cells {
        assert!(
            (blocks, lines) == (1, 0) || blocks == 0,
            "row {row}, column {col} is drawn twice"
        );
        put(
            &mut rows,
            row,
            col,
            drawn(blocks == 1, top, bottom, left, right),
        );
    }

    rows.into_iter()
        .map(|row| row.into_iter().collect::<String>())
        .collect()
}
