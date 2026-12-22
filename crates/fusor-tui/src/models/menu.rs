//! Short lists drawn like the lead's picker: the critic's choices, and where
//! `/model save` can write.

use fusor_provider::catalogue::{MODELS, Tier};
use fusor_provider::models::same_model;

use super::*;
use crate::SaveOffer;
use crate::commands::payer;

/// Rows around the list: the title, how long a choice lasts and the keys.
const FRAME: usize = 3;
const MAX_DETAIL: usize = 4;

pub(crate) struct Menu {
    kind: Kind,
    /// The marked row's own name, so it stays put if the list changes under it.
    cursor: String,
    /// Why the last choice made here was refused, until the next key.
    pub(crate) refusal: Option<String>,
}

enum Kind {
    Critic,
    Save(Vec<SaveOffer>),
}

struct Item {
    id: String,
    name: String,
    in_use: bool,
    description: String,
    /// A price, or a short reason the row cannot be chosen.
    suffix: String,
    detail: String,
    usable: bool,
}

/// Every lead-tier model but the lead, by the first route that works.
fn critics(ctl: &Controls) -> Vec<Item> {
    let key = ctl.openai_key.is_some();
    let current = ctl.critic.active().map(|c| &c.model);
    let auto = ctl.critic_choice.as_deref() == Some("auto") && current.is_some();
    let mut known = vec![Destination::of(&ctl.model)];
    known.extend(ctl.sidekick.iter().chain(current).map(Destination::of));
    let sent = |model: &ModelRef, access| {
        let destination = Destination::of(model);
        let new = if known.contains(&destination) {
            ""
        } else {
            " · new destination"
        };
        format!("{} {}{new}", sent_to(&destination), payer(access))
    };
    let mut items = vec![Item {
        id: "none".into(),
        name: "None".into(),
        in_use: current.is_none(),
        description: "No extra review".into(),
        suffix: String::new(),
        detail: "The lead answers without an extra review.".into(),
        usable: true,
    }];
    let picked = ctl.roles.auto(&ctl.model, ctl.waiting().as_ref(), key);
    items.push(Item {
        id: "auto".into(),
        name: "Auto".into(),
        in_use: auto,
        description: "Fusor picks a lead-tier model".into(),
        suffix: String::new(),
        detail: match &picked {
            Some(model) => {
                let access = ctl
                    .roles
                    .usable(model, key)
                    .unwrap_or(ctl.access_for(model));
                format!("Picks {} now · {}", name(model), sent(model, access))
            }
            None => "No other lead-tier model is available.".into(),
        },
        usable: picked.is_some(),
    });
    let mut models = Vec::new();
    for row in MODELS.iter().filter(|row| row.tier == Tier::Lead) {
        let routes: Vec<_> = row
            .references()
            .map(|(provider, id)| ModelRef {
                provider,
                model: id.into(),
            })
            .collect();
        let route = routes
            .iter()
            .find(|m| Some(*m) == current)
            .or_else(|| routes.iter().find(|m| ctl.roles.usable(m, key).is_ok()))
            .unwrap_or(&routes[0]);
        if !same_model(route, &ctl.model) {
            models.push(route.clone());
        }
    }
    // A model named by hand keeps a row while it is in use.
    if let Some(current) = current.filter(|c| !models.contains(c)) {
        models.push(current.clone());
    }
    items.extend(models.into_iter().map(|model| {
        let (text, description) = label(&model);
        let price = ctl.switch.prices().lookup_ref(&model);
        let (suffix, detail, usable) = match ctl.roles.usable(&model, key) {
            Ok(access) => (
                price.map(rates).unwrap_or_default(),
                format!("{} · {}", model.model, sent(&model, access)),
                true,
            ),
            Err(no) => (no.mark.into(), format!("{text} {}.", no.why), false),
        };
        Item {
            name: text.to_owned(),
            description: description.into(),
            in_use: !auto && Some(&model) == current,
            id: model.to_string(),
            suffix,
            detail,
            usable,
        }
    }));
    items
}

fn places(offers: &[SaveOffer]) -> Vec<Item> {
    let item = |(i, offer): (usize, &SaveOffer)| Item {
        id: i.to_string(),
        name: offer.label.into(),
        in_use: false,
        description: String::new(),
        suffix: offer.file.clone(),
        detail: match &offer.lines {
            Ok(_) => format!("Writes the changes listed above to {}.", offer.file),
            Err(why) => why.clone(),
        },
        usable: offer.lines.is_ok(),
    };
    offers.iter().enumerate().map(item).collect()
}

impl Menu {
    pub(crate) fn critic(ctl: &Controls) -> Self {
        let items = critics(ctl);
        let start = items.iter().find(|i| i.in_use).unwrap_or(&items[0]);
        Self {
            cursor: start.id.clone(),
            kind: Kind::Critic,
            refusal: None,
        }
    }

    pub(crate) fn save(offers: Vec<SaveOffer>) -> Self {
        Self {
            cursor: "0".into(),
            kind: Kind::Save(offers),
            refusal: None,
        }
    }

    fn items(&self, ctl: &Controls) -> Vec<Item> {
        match &self.kind {
            Kind::Critic => critics(ctl),
            Kind::Save(offers) => places(offers),
        }
    }

    /// A model that became the lead has no row any more.
    fn position(&self, items: &[Item]) -> usize {
        items
            .iter()
            .position(|i| i.id == self.cursor)
            .or_else(|| items.iter().position(|i| i.in_use))
            .unwrap_or(0)
    }

    pub(crate) fn rows_wanted(&self, ctl: &Controls) -> u16 {
        let rows = self.items(ctl).len() + 7;
        u16::try_from(rows)
            .unwrap_or(PICKER_CAP)
            .clamp(PICKER_FLOOR, PICKER_CAP)
    }

    pub(super) fn lines(
        &self,
        ctl: &Controls,
        (width, height): (u16, u16),
        style: Style,
    ) -> Vec<Line<'static>> {
        let width = usize::from(width.min(MAX_WIDTH));
        let height = usize::from(height);
        let items = self.items(ctl);
        let index = self.position(&items);
        let item = &items[index];
        let detail = self.refusal.as_ref().unwrap_or(&item.detail);
        // Explanations wrap. The list scrolls before any of one is lost.
        let mut detail = words(detail, width);
        detail.truncate(MAX_DETAIL.min(height.saturating_sub(FRAME + 1)).max(1));
        let roomy = items.len() + detail.len() + FRAME + 3 <= height;
        let capacity = height.saturating_sub(FRAME + detail.len()).max(1);
        let first = (index + 1).saturating_sub(capacity);
        let last = (first + capacity).min(items.len());
        let (title, subtitle, enter) = match &self.kind {
            Kind::Critic if width < 80 => (
                "Select critic",
                "enter: this session",
                "enter use this session · ",
            ),
            Kind::Critic => (
                "Select critic",
                "Enter uses your pick for this session only.",
                "enter use this session · ",
            ),
            Kind::Save(_) => (
                "Save these models",
                "New sessions start with them.",
                "enter save · ",
            ),
        };
        let mut heading = Line::from(Span::raw(title).bold());
        if items.len() > capacity {
            let count = format!("{}-{last} of {}", first + 1, items.len());
            counted(&mut heading, count, width);
        }
        let mut lines = vec![heading, Line::from(subtitle).dim()];
        if roomy {
            lines.push(Line::default());
        }
        let column = items
            .iter()
            .map(|i| i.name.width() + 4)
            .max()
            .unwrap_or_default();
        let description = items
            .iter()
            .all(|i| 7 + column + i.description.width() + 2 + i.suffix.width() <= width);
        for (i, item) in items.iter().enumerate().take(last).skip(first) {
            let cursor = if i == index {
                Span::styled("❯", style)
            } else {
                Span::raw(" ")
            };
            let mark = if item.in_use { " ✓" } else { "" };
            // A name stays whole. A price goes first, then a reason, which the detail repeats.
            let room = width.saturating_sub(7 + item.name.width() + mark.width());
            let suffix = if item.suffix.width() + 2 <= room {
                item.suffix.as_str()
            } else {
                ""
            };
            let mut text = format!("{}{mark}", item.name);
            if description && !item.description.is_empty() {
                text.push_str(&" ".repeat(column.saturating_sub(text.width())));
            }
            let mut line = Line::from(vec![
                cursor,
                Span::raw(format!("   {}. ", i + 1)),
                Span::raw(text),
            ]);
            if description {
                line.push_span(Span::raw(item.description.clone()).dim());
            }
            if !suffix.is_empty() {
                right(&mut line, Span::raw(suffix.to_owned()), width);
            }
            lines.push(if item.usable { line } else { line.dim() });
        }
        if roomy {
            lines.push(Line::default());
        }
        lines.extend(detail.into_iter().map(Line::from));
        if roomy {
            lines.push(Line::default());
        }
        let enter = if item.usable { enter } else { "" };
        let footer = [
            format!("↑↓ move · 1-9 jump · {enter}esc close"),
            format!("↑↓ move · {enter}esc close"),
            format!("{enter}esc close"),
            "enter · esc".to_owned(),
        ]
        .into_iter()
        .find(|text| text.width() <= width)
        .unwrap_or_else(|| "esc".to_owned());
        lines.push(Line::from(footer).dim());
        lines.into_iter().map(|line| fit(line, width)).collect()
    }
}

/// Breaks between words, and inside one only when it is wider than the screen.
fn words(text: &str, width: usize) -> Vec<String> {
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
    let (Some(menu), Some(ctl)) = (&mut app.menu, &app.ctl) else {
        return;
    };
    menu.refusal = None;
    if key.code == KeyCode::Esc {
        return app.close_overlay_by(key);
    }
    if !key.modifiers.is_empty() {
        return;
    }
    let items = menu.items(ctl);
    let i = menu.position(&items);
    let target = match key.code {
        KeyCode::Up => i.checked_sub(1),
        KeyCode::Down => Some(i + 1),
        KeyCode::Char(digit @ '1'..='9') => Some(digit as usize - '1' as usize),
        KeyCode::Enter if items[i].usable => {
            app.notice = None;
            match &menu.kind {
                Kind::Critic => {
                    let id = items[i].id.clone();
                    commands::change_critic(app, &id);
                }
                Kind::Save(offers) => {
                    let said = match (offers[i].save)() {
                        Ok(lines) => lines.join("\n"),
                        Err(why) => format!(
                            "{why}\nCould not save the models. This session still uses them."
                        ),
                    };
                    app.transcript.aside_note(&said);
                    app.close_overlay();
                }
            }
            if app.menu.is_none() {
                app.wait_out(key);
            }
            return;
        }
        _ => None,
    };
    if let Some(item) = target.and_then(|i| items.get(i)) {
        menu.cursor.clone_from(&item.id);
    }
}

#[cfg(test)]
mod tests;
