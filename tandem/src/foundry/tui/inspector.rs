//! Contextual Inspector pane for the selected Room, Agent, Repo, Sprint, Spec, Task, Query, PR, or Settings.

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};

use super::app::Snapshot;
use super::fortress::floor6::whereabouts;
use super::right_column::{InspectorTarget, render_header};
use super::theme::Palette;
use super::views::HIT_VIEW_OPTION_BASE;
use crate::factory::redact::{RedactContext, redact};
use crate::foundry::store::models::IdeaStatus;
use crate::foundry::tui::chat_pane::wrap;
use crate::sanitize::clean;
use crate::ui::hits::{Hit, HitMap};

pub const HIT_INSP_PRIMARY: usize = 13_001;
pub const HIT_INSP_SECONDARY: usize = 13_002;
pub const MAX_DIFF_PREVIEW_LINES: usize = 20;

fn kv(area: Rect, y: &mut u16, buf: &mut Buffer, k: &str, v: &str, p: &Palette) {
    if *y >= area.bottom() {
        return;
    }
    let key_s = format!("{k}: ");
    buf.set_stringn(
        area.x + 1,
        *y,
        &key_s,
        usize::from(area.width.saturating_sub(2)),
        Style::default().bg(p.bg_panel).fg(p.slate),
    );
    let vx = area.x + 1 + key_s.len() as u16;
    if vx < area.right() {
        buf.set_stringn(
            vx,
            *y,
            v,
            usize::from(area.right().saturating_sub(vx).saturating_sub(1)),
            Style::default().bg(p.bg_panel).fg(p.white),
        );
    }
    *y += 1;
}

struct Button<'a> {
    label: &'a str,
    color: ratatui::style::Color,
    hit_id: usize,
}

fn button(
    area: Rect,
    y: &mut u16,
    buf: &mut Buffer,
    btn: Button<'_>,
    p: &Palette,
    hits: &mut HitMap,
) {
    if *y >= area.bottom() {
        return;
    }
    let w = btn.label.chars().count() as u16;
    buf.set_stringn(
        area.x + 1,
        *y,
        btn.label,
        usize::from(area.width.saturating_sub(2)),
        Style::default()
            .bg(p.bg_elevated)
            .fg(btn.color)
            .add_modifier(Modifier::BOLD),
    );
    hits.push(Rect::new(area.x + 1, *y, w, 1), Hit::Row(btn.hit_id));
    *y += 1;
}

fn draw_text(
    area: Rect,
    y: &mut u16,
    buf: &mut Buffer,
    text: &str,
    color: ratatui::style::Color,
    p: &Palette,
) {
    let width = usize::from(area.width.saturating_sub(2)).max(8);
    for line in wrap(text, width) {
        if *y >= area.bottom() {
            break;
        }
        buf.set_stringn(
            area.x + 1,
            *y,
            &line,
            width,
            Style::default().bg(p.bg_panel).fg(color),
        );
        *y += 1;
    }
}

pub fn render_inspector(
    area: Rect,
    buf: &mut Buffer,
    snapshot: &Snapshot,
    target: &InspectorTarget,
    pr_diff_preview: Option<&str>,
    palette: &Palette,
    hits: &mut HitMap,
) {
    if area.height == 0 || area.width < 12 {
        return;
    }
    let badge = match target {
        InspectorTarget::Room(_) => "ROOM",
        InspectorTarget::Agent(_) => "AGENT",
        InspectorTarget::Repo(_) => "REPO",
        InspectorTarget::Sprint(_) => "SPRINT",
        InspectorTarget::Spec(_) => "SPEC",
        InspectorTarget::Task(_) => "TASK",
        InspectorTarget::Idea(_) => "IDEA",
        InspectorTarget::Query(_) => "QUERY",
        InspectorTarget::Pr(_) => "PR",
        InspectorTarget::Settings => "CONFIG",
    };
    render_header(
        area,
        area.y,
        buf,
        "CONTEXTUAL INSPECTOR",
        badge,
        palette.amber,
        palette,
    );
    let mut y = area.y + 1;

    match target {
        InspectorTarget::Room(room) => {
            kv(area, &mut y, buf, "Room", room, palette);
            let mandate = match room.as_str() {
                "FORGE" => "Core backend, infra, heavy feature builds.",
                "WORKSHOP" => "UI/UX prototyping, copy, creative brainstorming.",
                "ARCHIVES" => "Research, analytics, docs, finance/admin deep work.",
                "TAVERN" => "Standups, town halls, alignment, celebrations.",
                "DEPOT" => "Demos, staging, client & deployment handoffs.",
                "BASTION" => "Incidents, war rooms, security audits, launches.",
                _ => "Foundry room.",
            };
            draw_text(area, &mut y, buf, mandate, palette.slate, palette);
            let here = snapshot
                .slots
                .values()
                .filter(|s| whereabouts(s) == room.as_str())
                .count();
            kv(area, &mut y, buf, "Agents", &here.to_string(), palette);
            button(
                area,
                &mut y,
                buf,
                Button {
                    label: "[DISPATCH HERE]",
                    color: palette.cyan,
                    hit_id: HIT_INSP_PRIMARY,
                },
                palette,
                hits,
            );
        }
        InspectorTarget::Agent(slot_idx) => {
            if let Some(slot) = snapshot.slots.values().find(|s| s.slot_index == *slot_idx) {
                kv(area, &mut y, buf, "Name", &clean(&slot.dwarf_name), palette);
                let role = match slot.slot_index {
                    0 => &slot.dwarf_role,
                    _ => &slot.tech_role,
                };
                kv(area, &mut y, buf, "Role", &clean(role), palette);
                kv(
                    area,
                    &mut y,
                    buf,
                    "Status",
                    &format!("{:?}", slot.status),
                    palette,
                );
                kv(area, &mut y, buf, "Room", whereabouts(slot), palette);
                kv(
                    area,
                    &mut y,
                    buf,
                    "Repo",
                    slot.repo_id.as_deref().unwrap_or("—"),
                    palette,
                );
                kv(
                    area,
                    &mut y,
                    buf,
                    "Task",
                    slot.current_task.as_deref().unwrap_or("idle"),
                    palette,
                );
                if !slot.activity.is_empty() {
                    draw_text(
                        area,
                        &mut y,
                        buf,
                        &clean(&slot.activity),
                        palette.slate,
                        palette,
                    );
                }
                button(
                    area,
                    &mut y,
                    buf,
                    Button {
                        label: "[INSPECT LOGS]",
                        color: palette.cyan,
                        hit_id: HIT_INSP_PRIMARY,
                    },
                    palette,
                    hits,
                );
            } else {
                draw_text(
                    area,
                    &mut y,
                    buf,
                    "Agent no longer active.",
                    palette.slate,
                    palette,
                );
            }
        }
        InspectorTarget::Repo(repo_id) => {
            if let Some(repo) = snapshot.repos.get(repo_id) {
                kv(area, &mut y, buf, "Repo", &clean(&repo.name), palette);
                kv(area, &mut y, buf, "Branch", &clean(&repo.branch), palette);
                kv(area, &mut y, buf, "CI", &clean(&repo.ci_status), palette);
                if !repo.stack.is_empty() {
                    kv(area, &mut y, buf, "Stack", &clean(&repo.stack), palette);
                }
                button(
                    area,
                    &mut y,
                    buf,
                    Button {
                        label: "[SCOPE TO REPO]",
                        color: palette.cyan,
                        hit_id: HIT_INSP_PRIMARY,
                    },
                    palette,
                    hits,
                );
                button(
                    area,
                    &mut y,
                    buf,
                    Button {
                        label: "[CLEAR SCOPE]",
                        color: palette.slate,
                        hit_id: HIT_INSP_SECONDARY,
                    },
                    palette,
                    hits,
                );
            } else {
                draw_text(
                    area,
                    &mut y,
                    buf,
                    "Repository not found.",
                    palette.slate,
                    palette,
                );
            }
        }
        InspectorTarget::Sprint(id) => {
            kv(area, &mut y, buf, "Sprint", &clean(id), palette);
            let tasks: Vec<_> = snapshot
                .tasks
                .values()
                .filter(|t| t.sprint.as_deref() == Some(id.as_str()))
                .collect();
            let done = tasks.iter().filter(|t| t.status.is_finished()).count();
            kv(
                area,
                &mut y,
                buf,
                "Tasks",
                &format!("{done}/{} done", tasks.len()),
                palette,
            );
            button(
                area,
                &mut y,
                buf,
                Button {
                    label: "[OPEN SPRINTS]",
                    color: palette.amber,
                    hit_id: HIT_INSP_PRIMARY,
                },
                palette,
                hits,
            );
        }
        InspectorTarget::Spec(id) => {
            kv(area, &mut y, buf, "Spec", &clean(id), palette);
            if let Some(prog) = snapshot
                .progress
                .get(&(crate::foundry::store::Table::Spec, id.clone()))
            {
                kv(area, &mut y, buf, "Status", &clean(&prog.status), palette);
                kv(
                    area,
                    &mut y,
                    buf,
                    "Progress",
                    &format!("{:.0}%", prog.percent),
                    palette,
                );
            }
            button(
                area,
                &mut y,
                buf,
                Button {
                    label: "[FILTER TASKS]",
                    color: palette.cyan,
                    hit_id: HIT_INSP_PRIMARY,
                },
                palette,
                hits,
            );
        }
        InspectorTarget::Task(id) => {
            if let Some(task) = snapshot.tasks.get(id) {
                kv(area, &mut y, buf, "Code", &clean(&task.code), palette);
                kv(area, &mut y, buf, "Title", &clean(&task.title), palette);
                kv(
                    area,
                    &mut y,
                    buf,
                    "Status",
                    &format!("{:?}", task.status),
                    palette,
                );
                kv(
                    area,
                    &mut y,
                    buf,
                    "Repo",
                    task.repo_id.as_deref().unwrap_or("—"),
                    palette,
                );
                kv(
                    area,
                    &mut y,
                    buf,
                    "Room",
                    task.room_id.as_deref().unwrap_or("—"),
                    palette,
                );
                kv(
                    area,
                    &mut y,
                    buf,
                    "Assignee",
                    task.assignee.as_deref().unwrap_or("—"),
                    palette,
                );
                button(
                    area,
                    &mut y,
                    buf,
                    Button {
                        label: "[CYCLE STATUS]",
                        color: palette.amber,
                        hit_id: HIT_INSP_PRIMARY,
                    },
                    palette,
                    hits,
                );
            } else {
                draw_text(area, &mut y, buf, "Task not found.", palette.slate, palette);
            }
        }
        InspectorTarget::Idea(id) => {
            if let Some(idea) = snapshot.ideas.get(id) {
                let ctx = RedactContext::from_env();
                kv(
                    area,
                    &mut y,
                    buf,
                    "Idea",
                    &crate::foundry::orchestrator::intake::label(&idea.id),
                    palette,
                );
                let safe_title = redact(&clean(&idea.title), &ctx).into_string();
                kv(area, &mut y, buf, "Title", &safe_title, palette);
                kv(
                    area,
                    &mut y,
                    buf,
                    "Status",
                    &format!("{:?}", idea.status),
                    palette,
                );
                if let Some(verdict) = &idea.verdict {
                    let v = redact(&clean(verdict), &ctx).into_string();
                    kv(area, &mut y, buf, "Verdict", &v, palette);
                }
                if let Some(effort) = &idea.effort {
                    let e = redact(&clean(effort), &ctx).into_string();
                    kv(area, &mut y, buf, "Effort", &e, palette);
                }
                if let Some(sprint) = &idea.sprint {
                    kv(area, &mut y, buf, "Sprint", &clean(sprint), palette);
                }
                if let Some(spec) = &idea.spec {
                    kv(area, &mut y, buf, "Spec", &clean(spec), palette);
                }
                button(
                    area,
                    &mut y,
                    buf,
                    Button {
                        label: "[RETRY ASSESSMENT]",
                        color: palette.amber,
                        hit_id: HIT_INSP_PRIMARY,
                    },
                    palette,
                    hits,
                );
                let safe_text = redact(&clean(&idea.text), &ctx).into_string();
                draw_text(area, &mut y, buf, &safe_text, palette.white, palette);
                if !idea.risks.is_empty() && y < area.bottom() {
                    let risks = idea
                        .risks
                        .iter()
                        .map(|r| redact(&clean(r), &ctx).into_string())
                        .collect::<Vec<_>>()
                        .join("; ");
                    draw_text(
                        area,
                        &mut y,
                        buf,
                        &format!("Risks: {risks}"),
                        palette.amber,
                        palette,
                    );
                }
                if !idea.options.is_empty() && y < area.bottom() {
                    let chosen = idea.chosen_option.map(|n| n as usize);
                    for (at, option) in idea.options.iter().enumerate() {
                        if y >= area.bottom() {
                            break;
                        }
                        let mark = if chosen == Some(at + 1) { ">" } else { " " };
                        let text = redact(&clean(option), &ctx).into_string();
                        let top = y;
                        draw_text(
                            area,
                            &mut y,
                            buf,
                            &format!("{mark}[{}] {text}", at + 1),
                            palette.cyan,
                            palette,
                        );
                        if idea.status == IdeaStatus::Assessed && at < 9 {
                            hits.push(
                                Rect::new(area.x + 1, top, area.width.saturating_sub(2), y - top),
                                Hit::Row(HIT_VIEW_OPTION_BASE + at),
                            );
                        }
                    }
                }
                if y < area.bottom() {
                    kv(
                        area,
                        &mut y,
                        buf,
                        "Comments",
                        &idea.comments.len().to_string(),
                        palette,
                    );
                    for comment in idea.comments.iter().rev().take(6) {
                        if y >= area.bottom() {
                            break;
                        }
                        let author = redact(&clean(&comment.author.id), &ctx).into_string();
                        let ctext = redact(&clean(&comment.text), &ctx).into_string();
                        draw_text(
                            area,
                            &mut y,
                            buf,
                            &format!("{author}: {ctext}"),
                            palette.slate,
                            palette,
                        );
                    }
                }
            } else {
                draw_text(area, &mut y, buf, "Idea not found.", palette.slate, palette);
            }
        }
        InspectorTarget::Query(id) => {
            if let Some(q) = snapshot.questions.get(id) {
                kv(area, &mut y, buf, "Query", &clean(&q.id), palette);
                kv(
                    area,
                    &mut y,
                    buf,
                    "Status",
                    &format!("{:?}", q.status),
                    palette,
                );
                kv(
                    area,
                    &mut y,
                    buf,
                    "Repo",
                    q.repo_id.as_deref().unwrap_or("—"),
                    palette,
                );
                draw_text(area, &mut y, buf, &clean(&q.prompt), palette.white, palette);
                if let Some(ans) = &q.answer {
                    kv(area, &mut y, buf, "Answer", &clean(ans), palette);
                }
            } else {
                draw_text(
                    area,
                    &mut y,
                    buf,
                    "Query resolved or missing.",
                    palette.slate,
                    palette,
                );
            }
        }
        InspectorTarget::Pr(id) => {
            if let Some(pr) = snapshot.prs.get(id) {
                kv(
                    area,
                    &mut y,
                    buf,
                    "PR",
                    &format!("#{}", pr.pr_number),
                    palette,
                );
                kv(
                    area,
                    &mut y,
                    buf,
                    "Branch",
                    &clean(&pr.head_branch),
                    palette,
                );
                kv(area, &mut y, buf, "CI", &clean(&pr.ci_status), palette);
                kv(
                    area,
                    &mut y,
                    buf,
                    "Review",
                    &clean(&pr.review_status),
                    palette,
                );
                if let Some(group) = &pr.merge_set {
                    kv(area, &mut y, buf, "Set", &clean(group), palette);
                }
                button(
                    area,
                    &mut y,
                    buf,
                    Button {
                        label: "[APPROVE]",
                        color: palette.cyan,
                        hit_id: HIT_INSP_PRIMARY,
                    },
                    palette,
                    hits,
                );
                button(
                    area,
                    &mut y,
                    buf,
                    Button {
                        label: "[MERGE]",
                        color: palette.emerald,
                        hit_id: HIT_INSP_SECONDARY,
                    },
                    palette,
                    hits,
                );
                if let Some(diff) = pr_diff_preview {
                    render_diff_preview(area, &mut y, buf, diff, palette);
                }
            } else {
                draw_text(
                    area,
                    &mut y,
                    buf,
                    "Pull request not found.",
                    palette.slate,
                    palette,
                );
            }
        }
        InspectorTarget::Settings => {
            draw_text(
                area,
                &mut y,
                buf,
                "Edit theme, canvas toggles, automation, repository links, and auth/model settings.",
                palette.slate,
                palette,
            );
        }
    }
}

fn render_diff_preview(area: Rect, y: &mut u16, buf: &mut Buffer, raw: &str, p: &Palette) {
    let ctx = RedactContext::from_env();
    let redacted = redact(&clean(raw), &ctx).to_string();
    for line in redacted.lines().take(MAX_DIFF_PREVIEW_LINES) {
        if *y >= area.bottom() {
            break;
        }
        let color = if line.starts_with("+++") || line.starts_with("---") {
            p.amber
        } else if line.starts_with("@@") {
            p.cyan
        } else if line.starts_with('+') {
            p.emerald
        } else if line.starts_with('-') {
            p.crimson
        } else {
            p.slate
        };
        buf.set_stringn(
            area.x + 1,
            *y,
            line,
            usize::from(area.width.saturating_sub(2)),
            Style::default().bg(p.bg_void).fg(color),
        );
        *y += 1;
    }
}
