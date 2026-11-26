//! The parts of the form that only exist when attached to a running daemon: the header, the
//! status strip, a key's tier line, and the Apply and conflict pages. The wording matches the web
//! configurator's (`web/src/lib/live.ts`, `LiveStrip`, `Apply`).

use audigma_engine::ConfigState;
use audigma_settings::ApplyTier;
use ratatui::style::Color;

use super::*;
use crate::live::{ApplyReport, ConfigError, FileComparison, Side};
use crate::tui::app::{Last, LiveState, effect, key_list, report_effect};

pub(super) fn tier_style(tier: ApplyTier) -> Style {
    match tier {
        ApplyTier::Live => OK,
        ApplyTier::Rebuild => Style::new().fg(Color::Blue),
        ApplyTier::Session => WARN,
        ApplyTier::Restart => ERR,
        ApplyTier::None => DIM,
    }
}

fn show(v: &Option<toml::Value>) -> String {
    match v {
        None => "(unset)".into(),
        Some(v) => show_value(&serde_json::to_value(v).unwrap_or(serde_json::Value::Null)),
    }
}

fn plural(n: usize, one: &str, many: &str) -> String {
    format!("{n} {}", if n == 1 { one } else { many })
}

/// What the running configuration has that the config file does not: `key: file → running`, up
/// to `limit` rows, or the sentence saying why there is nothing to compare with. Empty when the
/// file holds the running configuration.
pub(super) fn unsaved_lines(file: &FileComparison, w: u16, limit: usize) -> Vec<Line<'static>> {
    if let Some(issue) = file.issue() {
        return render(&issue, w, WARN);
    }
    let all = file.unsaved();
    let mut lines: Vec<Line> = all
        .iter()
        .take(limit)
        .map(|c| {
            Line::from(vec![
                Span::raw("  "),
                Span::styled(c.key.clone(), BOLD),
                Span::raw(format!(": {} → {}", show(&c.old), show(&c.new))),
            ])
        })
        .collect();
    if all.len() > limit {
        lines.push(Line::styled(
            format!("  and {} more", all.len() - limit),
            DIM,
        ));
    }
    lines
}

/// Review's section for the same list.
pub(super) fn unsaved_section(file: &FileComparison, w: u16) -> Vec<Line<'static>> {
    let title = match file {
        FileComparison::Differs { unsaved } => {
            format!("Not in the config file ({})", unsaved.len())
        }
        _ => "Not in the config file".to_string(),
    };
    let mut lines = vec![Line::styled(title, BOLD)];
    let rows = unsaved_lines(file, w, usize::MAX);
    if rows.is_empty() {
        lines.push(Line::styled("  none", OK));
    }
    lines.extend(rows);
    lines
}

pub(super) fn header(app: &App, live: &LiveState) -> Line<'static> {
    let info = live.info();
    let saved = match &info.file {
        FileComparison::Differs { unsaved } if !unsaved.is_empty() => {
            format!("unsaved ({})", unsaved.len())
        }
        file if file.state() == ConfigState::Unsaved => "unsaved".to_string(),
        _ => "saved".to_string(),
    };
    let auto = if live.auto {
        "auto-apply on"
    } else if app.live_unapplied() {
        "auto-apply off · unapplied"
    } else {
        "auto-apply off"
    };
    Line::from(vec![
        Span::styled(" audigma configure ", BOLD.add_modifier(Modifier::REVERSED)),
        Span::raw(format!(
            " live: {} · rev {} · {saved} · {auto}",
            live.label, info.revision
        )),
    ])
}

/// The line under the settings: what the last apply left to say. It stays until an edit changes
/// the answer and is blank when there is nothing to say.
pub(super) fn strip(f: &mut Frame, app: &App, area: Rect) {
    let Some(live) = app.live.as_deref() else {
        return;
    };
    let held = app.live_held();
    let (text, style) = if live.conflict.is_some() {
        (
            "c resolves · the running configuration changed; auto-apply and Apply are paused"
                .to_string(),
            WARN,
        )
    } else if !live.auto {
        return;
    } else if let Some(Last::Skipped(e)) = &live.last {
        (
            format!(
                "Not applied: {}. Nothing changed; the next edit tries again.",
                e.to_string().trim_end_matches('.')
            ),
            WARN,
        )
    } else if !held.is_empty() {
        let tier = held
            .iter()
            .map(|c| c.tier)
            .max()
            .unwrap_or(ApplyTier::Session);
        let keys: Vec<&str> = held.iter().map(|c| c.key.as_str()).collect();
        (
            format!(
                "A applies · {} wait ({}): {}",
                plural(held.len(), "change", "changes"),
                effect(tier),
                key_list(&keys)
            ),
            WARN,
        )
    } else if let Some(Last::Applied(r)) = &live.last {
        let keys: Vec<&str> = r.changes.iter().map(|c| c.key.as_str()).collect();
        (
            format!(
                "Applied ({}, revision {}): {}",
                report_effect(r),
                r.revision,
                key_list(&keys)
            ),
            OK,
        )
    } else {
        return;
    };
    let width = usize::from(area.width).saturating_sub(1);
    f.render_widget(
        Paragraph::new(Line::styled(format!(" {}", truncate(&text, width)), style)),
        area,
    );
}

/// `Applies: <effect>` for the focused key.
pub(super) fn applies_line(app: &App, tier: Option<ApplyTier>) -> Option<Line<'static>> {
    app.live.as_ref()?;
    let t = tier?;
    Some(Line::from(vec![
        Span::styled("Applies: ", BOLD),
        Span::styled(effect(t), tier_style(t)),
    ]))
}

fn page(f: &mut Frame, app: &App, area: Rect, title: &str) -> (Rect, [Rect; 2]) {
    let rows = Layout::vertical([
        Constraint::Length(1),
        Constraint::Min(0),
        Constraint::Length(1),
        Constraint::Length(1),
    ])
    .split(area);
    f.render_widget(Paragraph::new(super::header(app)), rows[0]);
    let block = Block::default().borders(Borders::ALL).title(title);
    let inner = block.inner(rows[1]);
    f.render_widget(block, rows[1]);
    (inner, [rows[2], rows[3]])
}

pub(super) fn draw_apply(f: &mut Frame, app: &App, area: Rect) {
    let (inner, [status, keys]) = page(f, app, area, " Apply to the running daemon ");
    let Some(live) = app.live.as_deref() else {
        return;
    };
    let w = inner.width;
    let info = live.info();
    let mut lines = vec![
        Line::from(vec![
            Span::styled(format!("Revision {}", info.revision), BOLD),
            Span::raw(" · "),
            match info.file.state() {
                ConfigState::Unsaved => Span::styled("running configuration not saved", WARN),
                _ => Span::styled("matches the config file", OK),
            },
        ]),
        Line::styled(format!("Config file: {}", info.config_path.display()), DIM),
    ];
    let unsaved = unsaved_lines(&info.file, w, 8);
    if info.file.issue().is_none() && !unsaved.is_empty() {
        lines.push(Line::styled("Not in the config file:", BOLD));
    }
    lines.extend(unsaved);
    lines.push(Line::default());
    if live.auto {
        lines.extend(render(
            "Auto-apply is on: the list below is what it held back (devices would be reopened) or could not apply.",
            w,
            DIM,
        ));
        lines.push(Line::default());
    }
    if let Some(r) = &live.applied {
        let what = if r.changes.is_empty() {
            "The daemon already ran this configuration.".to_string()
        } else {
            format!(
                "{}; {}.",
                plural(r.changes.len(), "change", "changes"),
                report_effect(r)
            )
        };
        lines.push(Line::styled(
            format!("Applied. {what} Revision {}.", r.revision),
            OK,
        ));
        lines.push(Line::default());
    }
    if let Some(e) = &live.error {
        lines.extend(render(e, w, ERR));
        lines.push(Line::default());
    }
    let mut pending = &info.pending_restart;
    if let Some(p) = &live.preview {
        pending = &p.pending_restart;
        if p.changes.is_empty() {
            lines.push(Line::from(
                "No changes: the daemon already runs this configuration.",
            ));
        }
        for c in &p.changes {
            lines.push(Line::from(vec![
                Span::styled(c.key.clone(), BOLD),
                Span::raw(format!("  {} → {}  ", show(&c.old), show(&c.new))),
                Span::styled(effect(c.tier), tier_style(c.tier)),
            ]));
        }
        if !p.changes.is_empty() {
            lines.push(Line::default());
            lines.push(Line::from(vec![
                Span::styled("Cost: ", BOLD),
                Span::raw(report_effect(p)),
            ]));
        }
    }
    if !pending.is_empty() {
        lines.push(Line::default());
        lines.extend(render(
            &format!(
                "Waiting for a restart: {}. The new value is kept and saved, but the daemon keeps running with the old one until it is restarted.",
                pending.join(", ")
            ),
            w,
            WARN,
        ));
    }
    lines.push(Line::default());
    lines.extend(render(
        "Apply keeps this page open and does not touch the config file; what you applied keeps running after you quit. Apply & Save also writes the daemon's config file and then closes the configurator.",
        w,
        DIM,
    ));
    f.render_widget(Paragraph::new(lines).wrap(Wrap { trim: false }), inner);
    status_line(f, app, status);
    f.render_widget(hints("Enter apply · s apply & save · Esc back"), keys);
}

/// The cost of one way out of a conflict, or why it cannot be taken.
fn cost(p: &Result<ApplyReport, ConfigError>) -> (String, Style) {
    match p {
        Ok(r) => (
            format!(
                "{}; {}.",
                plural(r.changes.len(), "change", "changes"),
                report_effect(r)
            ),
            DIM,
        ),
        Err(e) => (e.to_string(), ERR),
    }
}

pub(super) fn draw_conflict(f: &mut Frame, app: &App, area: Rect) {
    let (inner, [status, keys]) = page(f, app, area, " The running configuration changed ");
    let Some(live) = app.live.as_deref() else {
        return;
    };
    let Some(c) = &live.conflict else {
        return;
    };
    let w = usize::from(inner.width);
    let mut lines = render(
        &format!(
            "Another configurator, `audigma config apply` or a signal applied changes (now revision {}). Nothing of yours was applied. These keys differ:",
            c.revision
        ),
        inner.width,
        WARN,
    );
    lines.push(Line::default());

    let key_w = 26;
    let by_w = 7;
    let val_w = w.saturating_sub(key_w + by_w + 4) / 3;
    lines.push(Line::styled(
        format!(
            "{} {} {} {} {}",
            pad("Key", key_w),
            pad("When loaded", val_w),
            pad("Running now", val_w),
            pad("Mine", val_w),
            "By"
        ),
        BOLD,
    ));
    let room = usize::from(inner.height)
        .saturating_sub(lines.len() + 10)
        .max(1);
    for r in c.rows.iter().take(room) {
        let (by, style) = match r.changed_by {
            Side::Mine => ("mine", Style::default()),
            Side::Theirs => ("theirs", WARN),
            Side::Both => ("both", ERR),
        };
        lines.push(Line::from(vec![
            Span::raw(format!(
                "{} {} {} {} ",
                pad(&r.key, key_w),
                pad(&show(&r.base), val_w),
                pad(&show(&r.theirs), val_w),
                pad(&show(&r.mine), val_w)
            )),
            Span::styled(by, style),
        ]));
    }
    if c.rows.len() > room {
        lines.push(Line::styled(
            format!("… and {} more", c.rows.len() - room),
            DIM,
        ));
    }
    lines.push(Line::default());

    let theirs_only: Vec<&str> = c
        .rows
        .iter()
        .filter(|r| r.changed_by == Side::Theirs)
        .map(|r| r.key.as_str())
        .collect();
    let overwrite = if theirs_only.is_empty() {
        "apply my draft as it is (nothing they changed outside my keys)".to_string()
    } else {
        format!(
            "apply my draft as it is; also reverts {}",
            key_list(&theirs_only)
        )
    };
    let options = [
        (
            "Merge",
            "running configuration plus my changes (mine wins a shared key)".to_string(),
            cost(&c.merge_preview),
        ),
        ("Overwrite", overwrite, cost(&c.overwrite_preview)),
        (
            "Discard my changes",
            "reload the running configuration and drop what I changed".to_string(),
            (String::new(), DIM),
        ),
    ];
    for (i, (name, what, (cost, cost_style))) in options.into_iter().enumerate() {
        let on = i == live.sel;
        lines.push(Line::styled(
            truncate(&format!("{} {name}: {what}", if on { ">" } else { " " }), w),
            if on { selected() } else { BOLD },
        ));
        if !cost.is_empty() {
            lines.push(Line::styled(
                format!("    {}", truncate(&cost, w - 4)),
                cost_style,
            ));
        }
    }
    lines.push(Line::default());
    lines.push(Line::from(format!(
        "[{}] w  also save the config file after a merge or overwrite (closes)",
        if live.save_after { "x" } else { " " }
    )));
    if let Some(e) = &live.error {
        lines.push(Line::default());
        lines.extend(render(e, inner.width, ERR));
    }
    f.render_widget(Paragraph::new(lines), inner);
    status_line(f, app, status);
    f.render_widget(
        hints("↑↓ Enter choose · m merge · o overwrite · d discard · w also save · Esc back"),
        keys,
    );
}
