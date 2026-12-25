//! /status takes a snapshot of the roles in use. In particular, the lead
//! waiting for a change does not yet own the window or the profile.

use fusor_policy::PermissionMode;
use fusor_protocol::critic::Depth;
use fusor_protocol::{Access, Effort, ModelRef};
use fusor_provider::Destination;
use ratatui::style::Modifier;
use ratatui::text::{Line, Span};

use super::{Controls, no_session, payer, view};
use crate::app::App;
use crate::palette::Palette;
use crate::status::mode_name;
use crate::transcript::{Kind, Row};
use crate::{CriticChoice, model_name, sent_to};

struct Report<'a> {
    rows: Vec<Row>,
    colours: Palette,
    roles: &'a dyn crate::ModelRoles,
}

impl Report<'_> {
    fn group(&mut self, title: &'static str) {
        if !self.rows.is_empty() {
            self.rows.push(Row::new(Kind::Blank, ""));
        }
        let bold = self.colours.plain.add_modifier(Modifier::BOLD);
        self.rows.push(Row::report(
            "",
            2,
            Line::styled(title, bold),
            self.colours.dim,
        ));
    }

    fn row(&mut self, label: &str, value: impl Into<Line<'static>>) {
        self.rows
            .push(Row::report(label, 17, value, self.colours.dim));
    }

    fn fact(&mut self, label: &str, value: impl Into<String>, note: &str) {
        let mut line = Line::raw(value.into());
        if !note.is_empty() {
            line.push_span(Span::styled(format!("  {note}"), self.colours.dim));
        }
        self.row(label, line);
    }

    fn note(&mut self, label: &str, text: String) {
        self.row(label, Line::styled(text, self.colours.dim));
    }

    fn account(&mut self, model: &ModelRef, access: Access, source: Option<&str>) {
        let destination = sent_to(&Destination::of(model));
        let mut text = format!("{destination} {}", payer(access));
        match source {
            None | Some("") => {}
            Some("session") => text.push_str(", set in this session"),
            Some(origin @ ("built-in default" | "managed policy")) => {
                text.push_str(", ");
                text.push_str(origin);
            }
            Some(origin) => {
                text.push_str(if origin.starts_with("--") {
                    ", set by "
                } else {
                    ", set in "
                });
                text.push_str(origin);
            }
        }
        self.note("", text);
    }

    fn route(&mut self, model: &ModelRef, role: &str) {
        // Keep the full vendor/model id when the route is through OpenRouter.
        let note = match self.roles.gateway(model.provider) {
            Some(host) => &format!("{} · API at {host}", model.model),
            None => &model.model,
        };
        self.fact(crate::models::provider_name(model.provider), role, note);
    }

    fn session(&mut self, app: &App, ctl: &Controls) {
        self.group("This session");
        let s = &app.status;
        if let (Some(percent), Some(window)) = (s.context_percent(), s.window) {
            self.fact(
                "Context",
                percent,
                &format!("of {} tokens", grouped(window)),
            );
        } else {
            self.row("Context", "Window unknown");
        }
        self.row("Cost", grouped(s.spend()));
        self.row("Mode", mode_name(s.mode));
        self.row("Trust", ctl.trust.clone());
        let extensions = view(app).unwrap_or_default();
        let counts = crate::extensions::counts(&extensions, grouped);
        self.fact("Skills", counts, "/extensions");
        self.fact("Sandbox", "Off", "not in this build");
        let reviewer = if s.mode == PermissionMode::Auto {
            "not in this build. Requests come to you"
        } else {
            "not in this build"
        };
        self.fact("Auto reviewer", "Off", reviewer);
        if app.panel.scouts > 0 {
            self.row("Scouts", format!("{} active", grouped(app.panel.scouts)));
        }
        for state in crate::plan_prompt::status_lines(app) {
            self.row("ChatGPT plan", state);
        }
    }
}

/// Insert separators only in the whole part of a count or a dollar figure.
fn grouped(n: impl ToString) -> String {
    let mut digits = n.to_string();
    let mut at = digits.find('.').unwrap_or(digits.len());
    let start = digits.find(|c: char| c.is_ascii_digit()).unwrap_or(at);
    while at > start + 3 {
        at -= 3;
        digits.insert(at, ',');
    }
    digits
}

pub(super) fn status(app: &mut App) {
    let Some(ctl) = &app.ctl else {
        return no_session(app);
    };
    let mut out = Report {
        rows: Vec::new(),
        colours: app.palette(),
        roles: ctl.roles.as_ref(),
    };
    let waiting = ctl.waiting();
    let sidekick = ctl.sidekick();
    let critic = ctl.critic_role();
    let stopped = ctl.critic_switch.stopped();

    out.group("Models");
    let effort = format!("{} effort", ctl.effort.get().as_str());
    out.fact("Lead", model_name(&ctl.model), &effort);
    out.account(&ctl.model, ctl.lead_access(), ctl.lead_source());
    if let Some(next) = &waiting {
        out.fact(
            "Next lead",
            next.to_string(),
            &format!("from the {} · {effort}", ctl.change_time(next)),
        );
        out.account(next, ctl.access_for(next), Some("session"));
    }
    let source = ctl.sidekick_source.as_deref();
    if let Some(model) = &sidekick {
        let effort = ctl
            .sidekick_effort()
            .map(|e| format!("{} effort", e.as_str()));
        out.fact(
            "Sidekick",
            model_name(model),
            effort.as_deref().unwrap_or_default(),
        );
        out.account(model, ctl.access_for(model), source);
    } else {
        out.fact("Sidekick", "None", source.unwrap_or_default());
    }
    if let Some(sup) = ctl.sup.as_ref().filter(|sup| sup.accepting_tasks()) {
        let note = if sup.private_unavailable() {
            "Scouts read this folder as it is."
        } else {
            "Scouts read this folder as it is. Edits use a private copy."
        };
        out.fact("Delegation", "On", note);
    } else if let Some(sup) = &ctl.sup {
        let reason = if sup.run_report().stopped {
            "the supervisor stopped"
        } else if let Some(reason) = crate::sidekick::delegation_block(sup) {
            reason
        } else if sidekick.is_none() {
            "you chose no sidekick. /model sidekick NAME chooses one"
        } else {
            "the sidekick is unavailable"
        };
        out.fact("Delegation", "Off", reason);
    } else if let Some(reason) = ctl.delegation_off.as_deref().filter(|r| Some(*r) != source) {
        out.fact("Delegation", "Off", reason);
    }
    if let Some(role) = &critic {
        let depth = match role.depth {
            Depth::Context => "context",
            Depth::Diff => "diff",
        };
        // The critic runner always requests high effort, independently of /effort.
        let effort = Effort::High.as_str();
        out.fact(
            "Critic",
            model_name(&role.model),
            &format!("{effort} effort · {depth} review"),
        );
        out.account(&role.model, role.access, Some(&role.source));
        if let Some(why) = stopped {
            out.fact("", "Stopped", why);
        }
    } else if let CriticChoice::Off(source) = &ctl.critic {
        out.fact("Critic", "None", source);
    }

    out.session(app, ctl);
    out.group("Where your code goes");
    out.route(&ctl.model, "the lead");
    if let Some(model) = &sidekick {
        out.route(model, "the sidekick");
    }
    let active = critic.filter(|_| stopped.is_none()).map(|role| role.model);
    if let Some(model) = &active {
        out.route(model, "the critic");
    }
    // A review already sent can still retry after a change of critic.
    for model in ctl.critic_switch.in_flight() {
        if active.as_ref() != Some(&model) {
            out.route(&model, "a review in progress");
        }
    }
    if let Some(next) = waiting.filter(|m| Destination::of(m) != Destination::of(&ctl.model)) {
        out.route(&next, "the lead from the next turn");
    }
    for model in ctl.left_behind() {
        out.route(&model, "tasks in progress");
    }

    if let Some(warnings) = &ctl.startup_warnings {
        out.group("Startup warnings");
        out.rows
            .extend(app.start_note_rows(warnings, Kind::StartDiagnostic));
    }
    out.group("For a bug report");
    out.note("Session", ctl.lock.id().to_string());
    out.note("Profile", ctl.profile());
    app.transcript.block(out.rows);
}
