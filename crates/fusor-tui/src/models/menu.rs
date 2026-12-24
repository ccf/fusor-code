//! Where `/model save` can write, as a short list.

use super::*;
use crate::SaveOffer;

/// Rows around the list: the title, what saving does and the keys.
const FRAME: usize = 3;
const MAX_DETAIL: usize = 4;

pub(crate) struct Menu {
    offers: Vec<SaveOffer>,
    cursor: usize,
}

/// What a place's line says when the cursor is on it.
fn detail(offer: &SaveOffer) -> String {
    match &offer.lines {
        Ok(_) => format!("Writes the changes listed above to {}.", offer.file),
        Err(why) => why.clone(),
    }
}

impl Menu {
    pub(crate) fn save(offers: Vec<SaveOffer>) -> Self {
        Self { offers, cursor: 0 }
    }

    pub(crate) fn rows_wanted(&self) -> u16 {
        u16::try_from(self.offers.len() + 7)
            .unwrap_or(PICKER_CAP)
            .clamp(PICKER_FLOOR, PICKER_CAP)
    }

    pub(super) fn lines(&self, (width, height): (u16, u16), style: Style) -> Vec<Line<'static>> {
        let width = usize::from(width.min(MAX_WIDTH));
        let height = usize::from(height);
        let offers = &self.offers;
        let index = self.cursor;
        let usable = offers[index].lines.is_ok();
        // Explanations wrap. The list scrolls before any of one is lost.
        let most = MAX_DETAIL.min(height.saturating_sub(FRAME + 1)).max(1);
        let detail = limit_rows(words(&detail(&offers[index]), width), most, width);
        let roomy = offers.len() + detail.len() + FRAME + 3 <= height;
        let capacity = height.saturating_sub(FRAME + detail.len()).max(1);
        let first = (index + 1).saturating_sub(capacity);
        let last = (first + capacity).min(offers.len());
        let mut heading = Line::from(Span::raw("Save these models").bold());
        if offers.len() > capacity {
            let count = format!("{}-{last} of {}", first + 1, offers.len());
            counted(&mut heading, count, width);
        }
        let mut lines = vec![
            heading,
            Line::from("New sessions start with them.").style(Palette::DIM),
        ];
        if roomy {
            lines.push(Line::default());
        }
        for (i, offer) in offers.iter().enumerate().take(last).skip(first) {
            let cursor = if i == index {
                Span::styled("❯", style)
            } else {
                Span::raw(" ")
            };
            // The label stays whole. The detail repeats the file.
            let room = width.saturating_sub(7 + offer.label.width());
            let mut line = Line::from(vec![
                cursor,
                Span::raw(format!("   {}. ", i + 1)),
                Span::raw(offer.label),
            ]);
            if offer.file.width() + 2 <= room {
                right(&mut line, Span::raw(offer.file.clone()), width);
            }
            lines.push(if offer.lines.is_ok() {
                line
            } else {
                line.style(Palette::DIM)
            });
        }
        if roomy {
            lines.push(Line::default());
        }
        lines.extend(detail.into_iter().map(Line::from));
        if roomy {
            lines.push(Line::default());
        }
        let enter = if usable { "enter save · " } else { "" };
        let footer = [
            format!("↑↓ move · 1-9 jump · {enter}esc close"),
            format!("↑↓ move · {enter}esc close"),
            format!("{enter}esc close"),
            "enter · esc".to_owned(),
        ]
        .into_iter()
        .find(|text| text.width() <= width)
        .unwrap_or_else(|| "esc".to_owned());
        lines.push(Line::from(footer).style(Palette::DIM));
        lines.into_iter().map(|line| fit(line, width)).collect()
    }
}

/// Breaks between words, and inside one only when it is wider than the screen.
pub(crate) fn words(text: &str, width: usize) -> Vec<String> {
    let mut rows: Vec<String> = Vec::new();
    for word in text.split_whitespace() {
        match rows.last_mut() {
            Some(row) if row.width() + 1 + word.width() <= width => {
                row.push(' ');
                row.push_str(word);
            }
            _ => rows.extend(wrap(word, width as u16)),
        }
    }
    rows
}

pub(super) fn on_key(app: &mut App, key: KeyEvent) {
    let Some(menu) = &mut app.menu else { return };
    if key.code == KeyCode::Esc {
        return app.close_overlay_by(key);
    }
    if !key.modifiers.is_empty() {
        return;
    }
    let i = menu.cursor;
    let target = match key.code {
        KeyCode::Up => i.checked_sub(1),
        KeyCode::Down => Some(i + 1),
        KeyCode::Char(digit @ '1'..='9') => Some(digit as usize - '1' as usize),
        KeyCode::Enter if menu.offers[i].lines.is_ok() => {
            app.notice = None;
            let said = match (menu.offers[i].save)() {
                Ok(lines) => lines.join("\n"),
                Err(why) => {
                    format!("{why}\nCould not save the models. This session still uses them.")
                }
            };
            app.transcript.aside_note(&said);
            app.close_overlay_by(key);
            return;
        }
        _ => None,
    };
    if let Some(i) = target.filter(|i| *i < menu.offers.len()) {
        menu.cursor = i;
    }
}

#[cfg(test)]
mod tests;
