//! The launch wordmark, its "fuse" animation and the status line's spark.

use std::path::Path;
use std::time::{Duration, Instant};

use ratatui::Terminal;
use ratatui::backend::Backend;
use ratatui::buffer::{Buffer, CellWidth};
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};

use crate::render::draw_lines;
use crate::transcript::{Kind, Row};

/// The first chat's banner after applying the user's colour and motion preferences.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Banner {
    Animated,
    Static,
    Plain,
}

pub(crate) fn colour_enabled() -> bool {
    std::env::var_os("NO_COLOR").is_none_or(|s| s.is_empty())
}

/// The wordmark and the working spark use the same terminal palette, even when
/// the wordmark itself is turned off.
pub fn true_colour() -> bool {
    std::env::var("COLORTERM")
        .is_ok_and(|s| s.eq_ignore_ascii_case("truecolor") || s.eq_ignore_ascii_case("24bit"))
        && colour_enabled()
}

pub(crate) fn light_background() -> bool {
    std::env::var("COLORFGBG").is_ok_and(|s| matches!(s.rsplit(';').next(), Some("7" | "15")))
}

pub(crate) const HEIGHT: u16 = 10;
pub(crate) const MIN_WIDTH: u16 = 45;
pub(crate) const MIN_HEIGHT: u16 = 21;
const STEP_MS: u128 = 30;
const STEPS: u128 = 25;

const INDENT: &str = "  ";
const ROWS: [&str; 6] = [
    "███████╗██╗   ██╗███████╗ ██████╗ ██████╗",
    "██╔════╝██║   ██║██╔════╝██╔═══██╗██╔══██╗",
    "█████╗  ██║ ✦ ██║███████╗██║   ██║██████╔╝",
    "██╔══╝  ██║   ██║╚════██║██║   ██║██╔══██╗",
    "██║     ╚██████╔╝███████║╚██████╔╝██║  ██║",
    "╚═╝      ╚═════╝ ╚══════╝ ╚═════╝ ╚═╝  ╚═╝",
];
const TAG: &str = "a lead plans  ·  sidekicks do the legwork";

// The preview includes the blank cell at the end of the first row.
const WIDTH: usize = 42;
const U: std::ops::Range<usize> = 8..17;
const CORE: (usize, usize) = (2, 12);

type Rgb = [f64; 3];
/// Every letter but the U is this one blue, so the U is the only warm thing on screen.
pub(crate) const BLUE: Rgb = [59., 157., 255.];
const AMBER: Rgb = [255., 209., 102.];
const ORANGE: Rgb = [255., 154., 60.];
const WARM: [(f64, Rgb); 3] = [(0.0, AMBER), (0.55, ORANGE), (1.0, [255., 93., 93.])];
const WHITE: Rgb = [255.; 3];
const SPARK: Rgb = [255., 243., 176.];
const BANNER_DOT: char = '·';
// The dot operator stays one column wide even when the terminal widens ambiguous glyphs.
const WORKING_DOT: char = '⋅';

pub(crate) const SPARK_STEP: Duration = Duration::from_millis(220);
pub(crate) const RESTING_SPARK: (char, Color) = ('✦', Color::Rgb(255, 209, 102));

/// A pulse from sun yellow up to the resting spark in the U, then back down. It is never
/// the orange that says Fusor needs the person.
pub(crate) fn spark(elapsed: Duration) -> (char, Color) {
    let step = elapsed.as_millis() / SPARK_STEP.as_millis();
    match step % 4 {
        0 => (WORKING_DOT, colour(AMBER)),
        2 => {
            let (row, col) = CORE;
            let star = ROWS[row].chars().nth(col).expect("the spark in the U");
            (star, colour(SPARK))
        }
        _ => ('✧', colour(AMBER)),
    }
}

pub(crate) fn colour(rgb: Rgb) -> Color {
    // Python rounds ties to even, and only rounds after all the mixes.
    let [red, green, blue] = rgb.map(|v| v.round_ties_even() as u8);
    Color::Rgb(red, green, blue)
}

fn mix(a: Rgb, b: Rgb, k: f64) -> Rgb {
    let k = k.clamp(0.0, 1.0);
    std::array::from_fn(|i| a[i] + (b[i] - a[i]) * k)
}

fn ramp(stops: &[(f64, Rgb)], t: f64) -> Rgb {
    let t = t.clamp(0.0, 1.0);
    for &[(a, ca), (b, cb)] in stops.array_windows() {
        if t <= b {
            return mix(ca, cb, (t - a) / (b - a));
        }
    }
    stops[stops.len() - 1].1
}

fn ease(t: f64) -> f64 {
    let t = t.clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

fn rest(r: usize, c: usize, ch: char) -> Rgb {
    let col = if U.contains(&c) {
        ramp(&WARM, r as f64 / 5.0)
    } else {
        BLUE
    };
    if ch == '█' {
        col
    } else {
        mix([0.; 3], col, 0.55)
    }
}

fn fuse(r: usize, c: usize, ch: char, t: f64) -> Option<Rgb> {
    let centre = CORE.1 as f64;
    let reach = ease(t / 0.5);
    let left = centre * reach;
    let end = (WIDTH - 1) as f64;
    let right = end - (end - centre) * reach;
    let x = c as f64;
    if x > left && x < right {
        return None;
    }
    let col = rest(r, c, ch);
    if t < 0.5 {
        let side = BLUE;
        let edge = (x - left).abs().min((x - right).abs());
        let glow = 0.6 * (1.0 - edge / 2.5).max(0.0);
        return Some(mix(mix(side, col, 0.35), WHITE, glow));
    }
    let k = (t - 0.5) / 0.5;
    let dist = (x - centre).abs();
    let wave = (1.0 - (dist - k * WIDTH as f64 * 0.9).abs() / 4.0).max(0.0) * (1.0 - k);
    let heat = if U.contains(&c) {
        1.0 - ease(k / 0.6)
    } else {
        0.0
    };
    Some(mix(col, WHITE, (0.55 * wave).max(0.9 * heat)))
}

fn directory(cwd: &Path, home: &Path) -> String {
    // current_dir resolves symlinks. HOME may still use an alias like /var on macOS.
    let relative = cwd
        .strip_prefix(home)
        .ok()
        .or_else(|| cwd.strip_prefix(home.canonicalize().ok()?).ok());
    let mut text = match relative {
        Some(rest) if rest.as_os_str().is_empty() => "~".to_owned(),
        Some(rest) => format!("~/{}", rest.display()),
        None => cwd.display().to_string(),
    };
    // Even a directory containing a newline must occupy just one terminal row.
    text.retain(|ch| !ch.is_control());
    text
}

fn directory_line(path: &str, available: usize) -> String {
    // Count cells per grapheme, just as Ratatui renders them.
    let span = Span::raw(path);
    let graphemes = || span.styled_graphemes(Style::default());
    let mut columns: usize = graphemes()
        .map(|g| usize::from(g.symbol.cell_width()))
        .sum();
    if columns <= available {
        return path.to_owned();
    }
    // Drop whole graphemes until the suffix and the ellipsis fit.
    let mut suffix = path;
    for g in graphemes() {
        suffix = &suffix[g.symbol.len()..];
        columns -= usize::from(g.symbol.cell_width());
        if columns < available {
            break;
        }
    }
    format!("…{suffix}")
}

/// A time in [0, 1] for fuse, or None for the resting banner.
fn frame(t: Option<f64>, width: u16, version: &str, directory: &str) -> Vec<Line<'static>> {
    let mut lines = Vec::with_capacity(usize::from(HEIGHT));
    for (r, row) in ROWS.iter().enumerate() {
        let mut line = Line::from(INDENT);
        for (c, mut ch) in row.chars().enumerate() {
            let col = if (r, c) == CORE {
                if t.is_some_and(|t| t <= 0.62) {
                    ch = BANNER_DOT;
                }
                (t.is_none_or(|t| t >= 0.5)).then_some(SPARK)
            } else if ch == ' ' {
                None
            } else if let Some(t) = t {
                fuse(r, c, ch, t)
            } else {
                Some(rest(r, c, ch))
            };
            if let Some(col) = col {
                line.push_span(Span::styled(ch.to_string(), colour(col)));
            } else {
                line.push_span(" ");
            }
        }
        lines.push(line);
    }
    lines.push(Line::default());
    let shown = t.map_or(1.0, |t| ease((t - 0.75) / 0.25));
    if shown == 0.0 {
        lines.resize(usize::from(HEIGHT), Line::default());
        return lines;
    }
    let grey = (40.0 + 100.0 * shown) as u8;
    let fade = Style::new().fg(Color::Rgb(grey, grey, grey + 8));
    // The 41-cell tagline centres with one trailing space, trimmed in the preview.
    lines.push(Line::styled(format!("{INDENT}{TAG}"), fade));
    lines.push(Line::default());
    let mut title = title(version, directory, width);
    if shown < 1.0 {
        title = Line::styled(title.to_string(), fade);
    }
    lines.push(title);
    lines
}

pub(super) fn title(version: &str, directory: &str, width: u16) -> Line<'static> {
    let mut line = Line::from(vec![
        Span::raw(INDENT),
        Span::styled("Fusor Code", Style::new().add_modifier(Modifier::BOLD)),
        Span::raw(format!(" v{version}  ")),
    ]);
    let room = usize::from(width).saturating_sub(crate::words::line_width(&line));
    line.push_span(Span::styled(
        directory_line(directory, room),
        crate::palette::Palette::terminal().muted(),
    ));
    line
}

/// Until the banner settles, these are the last `HEIGHT` rows above the inline viewport.
/// Keep them separate from the transcript tail so a later resize cannot replay the logo.
pub(crate) struct Opening {
    mode: Banner,
    version: &'static str,
    directory: String,
    scanner: Option<fusor_secrets::Scanner>,
    start: Option<Instant>,
    step: u128,
    previous: Option<Buffer>,
}

impl Opening {
    pub fn new(
        mode: Banner,
        version: &'static str,
        cwd: &Path,
        home: &Path,
        scanner: Option<&fusor_secrets::Scanner>,
    ) -> Self {
        let path = directory(cwd, home);
        let path = crate::delegation::redacted(&path, scanner);
        Self {
            mode,
            version,
            directory: crate::shown_safely(&path),
            scanner: scanner.cloned(),
            start: None,
            step: 0,
            previous: None,
        }
    }

    pub fn heading(&self) -> Row {
        Row::new(
            Kind::StartTitle {
                version: self.version,
                plain: self.mode == Banner::Plain,
            },
            self.directory.clone(),
        )
    }

    pub fn finish(&mut self) {
        if self.mode == Banner::Animated {
            self.mode = Banner::Static;
        }
    }

    fn step_at(start: Instant, now: Instant) -> u128 {
        let step = (now - start).as_millis() / STEP_MS;
        // Keep the fuse live until the rig sends its key or resize.
        #[cfg(all(feature = "test-rig", debug_assertions))]
        if std::env::var("FUSOR_RIG_WAIT").as_deref() == Ok("banner") {
            return step.min(STEPS.div_ceil(2));
        }
        step
    }

    pub fn due(&self) -> bool {
        self.start
            .is_none_or(|start| Self::step_at(start, Instant::now()) > self.step)
    }

    // Anchor frame zero to the first paint, after the terminal has answered the
    // cursor query. Skip late frames instead of extending the animation.
    fn time_at(&mut self, now: Instant) -> Option<f64> {
        let start = *self.start.get_or_insert(now);
        self.step = Self::step_at(start, now);
        (self.mode == Banner::Animated && self.step < STEPS)
            .then_some(self.step as f64 / STEPS as f64)
    }

    /// The rows as they stay once the banner has settled.
    pub fn settled(&self, width: u16) -> Vec<Line<'static>> {
        self.lines(None, width)
    }

    fn lines(&self, t: Option<f64>, width: u16) -> Vec<Line<'static>> {
        let mut lines = frame(t, width, self.version, &self.directory);
        if let Some(scanner) = &self.scanner {
            for line in &mut lines[7..] {
                *line = crate::words::redact_line(std::mem::take(line), scanner);
            }
        }
        if self.mode == Banner::Plain {
            for line in &mut lines {
                *line = Line::from(line.to_string());
            }
        }
        lines
    }

    /// Insert once, then repaint only changing cells in place. The usual live draw
    /// restores the editor cursor. Returns true while transcript insertion must wait.
    pub fn draw<B: Backend>(&mut self, term: &mut Terminal<B>) -> Result<bool, B::Error> {
        let area = term.get_frame().area();
        // Ratatui clears the screen on a horizontal shrink. Don't reinsert a
        // clipped wordmark if the new terminal is too narrow.
        if area.width < MIN_WIDTH {
            return Ok(false);
        }
        let t = self.time_at(Instant::now());
        let lines = self.lines(t, area.width);
        if let Some(old) = &mut self.previous
            && area.width >= old.area.width
        {
            // On resize the cells may have moved and a longer directory may now fit.
            if t.is_none() {
                old.resize(Rect {
                    width: area.width,
                    ..old.area
                });
                old.reset();
            }
            let mut next = Buffer::empty(old.area);
            draw_lines(&lines, &mut next);
            // A height shrink can push the top rows into scrollback. Anchor the
            // remaining rows to the viewport and leave the scrolled rows alone.
            term.backend_mut().draw(
                old.diff_iter(&next).filter_map(|(x, r, cell)| {
                    area.y.checked_sub(HEIGHT - r).map(|y| (x, y, cell))
                }),
            )?;
            self.previous = Some(next);
        } else {
            // A horizontal shrink clears the screen, including the reserved rows.
            term.insert_before(HEIGHT, |buf| {
                draw_lines(&lines, buf);
                if t.is_some() {
                    self.previous = Some(buf.clone());
                }
            })?;
        }
        Ok(t.is_some())
    }
}

// The reader of the README's startup picture, shared with the terminal rig.
#[cfg(test)]
#[path = "../tests/terminal/picture.rs"]
mod picture;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::rows;
    use ratatui::backend::TestBackend;
    use ratatui::{TerminalOptions, Viewport};
    use unicode_width::UnicodeWidthChar;

    fn picture(t: Option<f64>) -> Buffer {
        let mut buf = Buffer::empty(Rect::new(0, 0, 44, HEIGHT));
        crate::render::draw_lines(&frame(t, 44, "test", "~/project"), &mut buf);
        buf
    }

    fn resting(mode: Banner, version: &'static str, cwd: &str, home: &str, width: u16) -> Buffer {
        let mut term = Terminal::with_options(
            TestBackend::new(width, HEIGHT + 1),
            TerminalOptions {
                viewport: Viewport::Inline(1),
            },
        )
        .unwrap();
        let mut opening = Opening::new(mode, version, Path::new(cwd), Path::new(home), None);
        assert!(!opening.draw(&mut term).unwrap());
        term.backend().buffer().clone()
    }

    #[test]
    fn the_banner_names_the_version_and_the_directory() {
        for version in ["preview", "local-build"] {
            let buf = resting(Banner::Static, version, "/work/repo", "/home/me", 80);
            assert_eq!(
                &rows(&buf)[7..10],
                [
                    format!("  {TAG}"),
                    String::new(),
                    format!("  Fusor Code v{version}  /work/repo")
                ]
            );
        }
    }

    #[test]
    fn fusor_code_is_bold_and_only_the_folder_is_quiet() {
        let buf = resting(Banner::Static, "preview", "/work", "/home/me", 80);
        for x in 2..12 {
            assert_eq!(buf[(x, 9)].fg, Color::Reset);
            assert_eq!(buf[(x, 9)].modifier, Modifier::BOLD);
        }
        assert_eq!(rows(&buf)[9], "  Fusor Code vpreview  /work");
        for x in 12..21 {
            assert_eq!(buf[(x, 9)].fg, Color::Reset);
            assert_eq!(buf[(x, 9)].modifier, Modifier::empty());
        }
        for x in 23..28 {
            assert_eq!(buf[(x, 9)].fg, Color::Reset);
            assert_eq!(buf[(x, 9)].modifier, Modifier::DIM);
        }
    }

    #[test]
    fn a_directory_inside_home_is_written_from_the_tilde() {
        for (cwd, expected) in [
            ("/Users/ccf", "~"),
            ("/Users/ccf/git", "~/git"),
            ("/Users/ccf/git/repo/src", "~/git/repo/src"),
            ("/Users/ccfoo", "/Users/ccfoo"),
            ("/work/repo", "/work/repo"),
        ] {
            for home in ["/Users/ccf", "/Users/ccf/"] {
                let buf = resting(Banner::Static, "test", cwd, home, 80);
                assert_eq!(
                    rows(&buf)[9],
                    format!("  Fusor Code vtest  {expected}"),
                    "{home}, {cwd}"
                );
            }
        }
    }

    #[test]
    fn a_long_directory_keeps_its_last_components() {
        let suffix = "/a-long-directory/with/nested/git/my-project";
        let path = format!("/work/界{suffix}");
        let width = suffix.len() as u16 + "  Fusor Code vtest  …".chars().count() as u16;
        let buf = resting(Banner::Static, "test", &path, "/home/me", width);
        assert_eq!(rows(&buf)[9], format!("  Fusor Code vtest  …{suffix}"));
        let buf = resting(Banner::Static, "test", suffix, "/home/me", width - 1);
        assert_eq!(rows(&buf)[9], format!("  Fusor Code vtest  {suffix}"));
        // Ratatui renders the two letters in لا in separate cells.
        let path = format!("/old/لا{suffix}");
        let buf = resting(Banner::Static, "test", &path, "/home/me", width + 3);
        assert_eq!(rows(&buf)[9], format!("  Fusor Code vtest  …/لا{suffix}"));
    }

    #[test]
    fn the_plain_banner_has_no_styles_on_the_information_lines() {
        let buf = resting(Banner::Plain, "test", "/work", "/home/me", 80);
        assert_eq!(rows(&buf)[9], "  Fusor Code vtest  /work");
        for x in 0..buf.area.width {
            assert_eq!(buf[(x, 9)].fg, Color::Reset);
            assert_eq!(buf[(x, 9)].bg, Color::Reset);
            assert_eq!(buf[(x, 9)].modifier, Modifier::empty());
        }
    }

    #[test]
    fn the_information_lines_fade_in_with_the_tagline() {
        for t in [0.0, 0.75] {
            let buf = picture(Some(t));
            for y in [7, 9] {
                assert!(rows(&buf)[y].is_empty());
            }
        }
        for t in [0.8, 0.9, 0.96] {
            let buf = picture(Some(t));
            for (x, y, ch) in [(2, 9, "F"), (13, 9, "v"), (20, 9, "~")] {
                assert_eq!(buf[(x, y)].symbol(), ch);
                assert_eq!(buf[(x, y)].fg, buf[(2, 7)].fg);
            }
        }
    }

    #[test]
    fn the_spark_cycles_through_four_steps() {
        let dot = ('⋅', Color::Rgb(255, 209, 102));
        let outline = ('✧', Color::Rgb(255, 209, 102));
        let star = ('✦', Color::Rgb(255, 243, 176));
        for (ms, expected) in [
            (0, dot),
            (219, dot),
            (220, outline),
            (440, star),
            (660, outline),
            (879, outline),
            (880, dot),
        ] {
            assert_eq!(spark(Duration::from_millis(ms)), expected, "{ms} ms");
        }
    }

    #[test]
    fn every_spark_glyph_is_one_column_wide() {
        for ms in [0, 220, 440, 660] {
            let (glyph, _) = spark(Duration::from_millis(ms));
            assert_eq!(glyph.width(), Some(1), "{glyph}");
            assert_eq!(glyph.width_cjk(), Some(1), "{glyph}");
        }
    }

    #[test]
    fn the_clock_starts_at_the_first_draw() {
        let mut opening = Opening::new(
            Banner::Animated,
            "test",
            Path::new("/"),
            Path::new("/"),
            None,
        );
        // Placing the viewport can take time while waiting for a cursor reply.
        let first = Instant::now() + Duration::from_secs(2);
        for (ms, t) in [
            (0, Some(0.0)),
            (29, Some(0.0)),
            (30, Some(0.04)),
            (749, Some(0.96)),
            (750, None),
        ] {
            assert_eq!(opening.time_at(first + Duration::from_millis(ms)), t);
        }
    }

    #[test]
    fn the_first_frame_shows_only_the_two_edges() {
        let first = picture(Some(0.0));
        assert_eq!(first[(2, 0)].fg, Color::Rgb(177, 216, 255));
        assert_eq!(first[(43, 1)].fg, Color::Rgb(173, 206, 239));
        for y in 0..HEIGHT {
            for x in 3..43 {
                assert_eq!(first[(x, y)].symbol(), " ");
            }
        }
    }

    #[test]
    fn the_two_sides_meet_at_the_u_at_half_time() {
        let before = picture(Some(0.499));
        assert_eq!(before[(13, 4)].symbol(), "█");
        assert_eq!(before[(14, 4)].symbol(), " ");
        assert_eq!(before[(15, 4)].symbol(), "█");
        let meeting = picture(Some(0.5));
        assert_eq!(meeting[(14, 4)].fg, Color::Rgb(255, 242, 237));
    }

    #[test]
    fn the_u_flashes_then_cools_to_warm() {
        for (t, expected) in [
            (0.5, Color::Rgb(255, 250, 240)),
            (0.6, Color::Rgb(255, 240, 204)),
            (0.8, Color::Rgb(255, 209, 102)),
        ] {
            assert_eq!(picture(Some(t))[(10, 0)].fg, expected);
        }
        // The ripple crosses the O before reaching the R.
        assert_eq!(picture(Some(0.7))[(28, 0)].fg, Color::Rgb(106, 180, 255));
        assert_eq!(picture(Some(0.8))[(36, 0)].fg, Color::Rgb(95, 175, 255));
    }

    #[test]
    fn the_spark_is_a_dot_then_a_star() {
        for (t, glyph) in [(0.499, " "), (0.5, "·"), (0.62, "·"), (0.621, "✦")] {
            assert_eq!(picture(Some(t))[(14, 2)].symbol(), glyph);
        }
    }

    #[test]
    fn the_last_frame_is_the_resting_banner() {
        assert_eq!(picture(Some(0.75))[(2, 7)].symbol(), " ");
        assert_eq!(picture(Some(0.8))[(2, 7)].fg, Color::Rgb(50, 50, 58));
        assert_eq!(
            frame(Some(1.0), 44, "test", "~/project"),
            frame(None, 44, "test", "~/project")
        );
    }

    #[test]
    fn resting_colours_match_the_reference() {
        let rest = picture(None);
        // Zero-based coordinates. Blocks are the one blue, shadow characters 55 percent of it,
        // the U its warm ramp, the spark pale gold.
        for (r, c, rgb) in [
            (0, 0, (59, 157, 255)),
            (0, 7, (32, 86, 140)),
            (0, 8, (255, 209, 102)),
            (4, 12, (255, 120, 78)),
            (5, 9, (140, 51, 51)),
            (2, 12, (255, 243, 176)),
            (0, 17, (59, 157, 255)),
            (0, 27, (59, 157, 255)),
            (0, 35, (59, 157, 255)),
            (1, 41, (32, 86, 140)),
            (7, 0, (140, 140, 148)),
        ] {
            assert_eq!(
                rest[(c + 2, r)].fg,
                Color::Rgb(rgb.0, rgb.1, rgb.2),
                "{r},{c}"
            );
        }
    }

    // The README opens with a picture of Fusor starting, built from captures of the
    // real program. Its last frame must match the resting banner, roles, input and status rows.
    #[tokio::test]
    async fn the_readme_logo_is_the_launch_banner() {
        use super::picture::{WIDTH, resting_rows};
        use crate::tests::{chat, env, launch};
        use fusor_agent::FakeProvider;
        use std::sync::Arc;

        let readme = include_str!("../../../README.md");
        assert!(readme.contains(r#"<img src="docs/assets/fusor-startup.svg""#));
        assert!(
            !readme.contains('█'),
            "the logo is drawn once, in the picture"
        );

        let svg = include_str!("../../../docs/assets/fusor-startup.svg");
        // GitHub shows a README's pictures through a proxy that plays only a picture
        // with nothing to fetch and nothing to run.
        for banned in [
            "<script",
            "href",
            "url(",
            "@import",
            "@font-face",
            "<foreignObject",
        ] {
            assert!(!svg.contains(banned), "{banned}");
        }
        assert!(svg.contains("prefers-reduced-motion"));

        // The wordmark is drawn as rectangles and the rest as text. Both are read back
        // cell by cell, so a banner that drifts from `frame` fails here.
        let rows = resting_rows(svg);
        let banner = frame(None, WIDTH, env!("CARGO_PKG_VERSION"), "~/src/app");
        // The wordmark, tagline and version, including the blank rows between them.
        for (r, line) in banner.iter().enumerate() {
            assert_eq!(rows[r], line.to_string().trim_end(), "row {r}");
        }
        assert_eq!(svg.matches("Fusor Code").count(), 1);

        assert_eq!(
            rows[17..19]
                .iter()
                .map(|s| s.trim())
                .collect::<Vec<_>>()
                .join(" "),
            "Trusted /Users/you/src/app. Fusor asks again only if its settings change. fusor trust --forget undoes it."
        );
        assert_eq!(
            rows[11..16],
            [
                "  Lead      Opus 5.5   Anthropic API key",
                "  Sidekick  Haiku 5.5  Anthropic API key",
                "  Critic    None",
                "",
                "  Your code goes to Anthropic. The sidekick edits in a private copy.",
            ]
        );
        let e = env();
        let mut l = launch(&e, Arc::new(FakeProvider::default()), None);
        l.stand_in = Some(fusor_protocol::ModelRef {
            provider: fusor_protocol::ProviderId::Anthropic,
            model: "claude-haiku-5-5".into(),
        });
        use fusor_protocol::Access;
        l.first_run.start = Some(crate::Start::new(
            [
                Some((&l.cfg.model, Access::Metered)),
                Some((l.stand_in.as_ref().unwrap(), Access::Metered)),
                None,
            ],
            Default::default(),
            |_| None,
            true,
            (0, 0),
            &fusor_secrets::Scanner::empty(),
        ));
        l.first_run.notes.push("Trusted /Users/you/src/app. Fusor asks again only if its settings change. fusor trust --forget undoes it.".into());
        let mut c = chat(l);
        c.app.status.delegating = true;
        c.app.background = crate::palette::Background::Dark;
        c.app.colour_enabled = true;
        c.app.true_colour = true;
        c.draw().unwrap();
        assert_eq!(rows[11..19], c.committed());
        let backend = c.term.backend();
        let editor = backend.cursor_position().y;
        let screen = crate::tests::rows(backend.buffer());
        assert_eq!(
            rows[22..25],
            screen[usize::from(editor - 1)..=usize::from(editor + 1)]
        );
        let Color::Rgb(r, g, b) = backend.buffer()[(0, editor - 1)].fg else {
            panic!("expected a true colour input rule");
        };
        let rule = format!(r##"fill="#{r:02x}{g:02x}{b:02x}">{}</tspan>"##, rows[22]);
        assert_eq!(svg.matches(&rule).count(), 2);
        assert_eq!(rows[25..27], c.app.status_rows(WIDTH));
        c.quit().await;
    }
}
