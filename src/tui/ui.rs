//! Rendering for the TUI. Pure functions over [`App`] state.

use ratatui::layout::{Alignment, Constraint, Direction, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{
    Block, Borders, Cell, Clear, Paragraph, Row, Scrollbar, ScrollbarOrientation, ScrollbarState,
    Table, TableState, Tabs, Wrap,
};
use ratatui::Frame;
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

use super::{
    App, ClickRegion, ClickTarget, ConfirmAction, ContainerRow, Overlay, SortKey, StatusSeverity,
    StepStatus, Tab, UiAction,
};
use crate::docker::model::{UpdateInfo, UpdateStatus};
use crate::util::format_bytes;

/// Record a clickable region.
fn push_region(regions: &mut Vec<ClickRegion>, x: u16, y: u16, width: u16, target: ClickTarget) {
    regions.push(ClickRegion {
        rect: Rect {
            x,
            y,
            width,
            height: 1,
        },
        target,
    });
}

/// Record an inert region over an overlay so clicks inside it neither act nor
/// dismiss it; only clicks outside the overlay fall through to the dismiss path.
fn push_overlay_backdrop(regions: &mut Vec<ClickRegion>, area: Rect) {
    regions.push(ClickRegion {
        rect: area,
        target: ClickTarget::Inert,
    });
}

/// Top-level draw entry point.
pub fn draw(f: &mut Frame, app: &App, regions: &mut Vec<ClickRegion>) {
    let theme = app.theme();
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(3), // tabs
            Constraint::Min(1),    // body
            Constraint::Length(2), // footer
        ])
        .split(f.area());

    // Base regions (tabs/rows/footer) are only clickable when no overlay is open.
    let base = matches!(app.overlay(), Overlay::None);

    draw_tabs(f, app, chunks[0], regions, base);
    match app.tab() {
        Tab::Images => draw_images(f, app, chunks[1], regions, base),
        Tab::Containers => draw_containers(f, app, chunks[1], regions, base),
        Tab::Space => draw_space(f, app, chunks[1], regions, base),
    }
    draw_footer(f, app, chunks[2], regions, base);

    match app.overlay() {
        Overlay::None => {}
        Overlay::Help => draw_help(f, app, regions),
        Overlay::Prune => draw_prune_menu(f, app, regions),
        Overlay::Palette => draw_palette(f, app, regions),
        Overlay::UpdateDetails => draw_update_details(f, app, regions),
        Overlay::ApplyProgress => draw_apply_progress(f, app, regions),
        Overlay::PruneProgress => draw_prune_progress(f, app, regions),
        Overlay::Confirm(action) => draw_confirm(f, app, action, regions),
        Overlay::Input => draw_input(f, app, regions),
        Overlay::HostPicker => draw_host_picker(f, app, regions),
        Overlay::Logs => draw_logs(f, app, regions),
        Overlay::Changelog | Overlay::ContainerInfo => draw_scroll_overlay(f, app, regions),
    }

    let bounds = f.area();
    for region in regions.iter_mut() {
        region.rect = region.rect.intersection(bounds);
    }
    regions.retain(|region| region.rect.width > 0 && region.rect.height > 0);

    let _ = theme;
}

fn draw_tabs(
    f: &mut Frame,
    app: &App,
    area: Rect,
    regions: &mut Vec<ClickRegion>,
    interactive: bool,
) {
    let theme = app.theme();
    let titles: Vec<Line> = Tab::ALL
        .iter()
        .map(|t| Line::from(format!(" {} ", t.title())))
        .collect();
    let block_title = format!(" DockerSmith · {} ", app.current_host_name());
    let tabs = Tabs::new(titles)
        .select(Tab::ALL.iter().position(|t| *t == app.tab()).unwrap_or(0))
        .block(
            Block::default()
                .borders(Borders::ALL)
                .border_style(Style::default().fg(theme.border))
                .title(Span::styled(
                    block_title.clone(),
                    Style::default()
                        .fg(theme.accent)
                        .add_modifier(Modifier::BOLD),
                )),
        )
        .style(Style::default().fg(theme.dim))
        .highlight_style(
            Style::default()
                .fg(theme.accent)
                .add_modifier(Modifier::BOLD),
        );
    f.render_widget(tabs, area);

    if interactive {
        push_region(
            regions,
            area.x + 1,
            area.y,
            block_title.width() as u16,
            ClickTarget::Action(UiAction::NextHost),
        );
        // Titles render inside the border as ` Title ` separated by ` | `.
        let mut x = area.x + 1;
        let y = area.y + 1;
        for t in Tab::ALL {
            let width = t.title().width() as u16 + 2;
            push_region(regions, x, y, width, ClickTarget::Tab(t));
            x += width + 3;
        }
    }
}

fn draw_images(f: &mut Frame, app: &App, area: Rect, regions: &mut Vec<ClickRegion>, base: bool) {
    let theme = app.theme();
    let header = sort_header(app, Tab::Images);
    let cols = [
        Constraint::Percentage(26),
        Constraint::Length(12),
        Constraint::Length(11),
        Constraint::Length(8),
        Constraint::Length(10),
        Constraint::Min(16),
    ];
    let widths = column_widths(area, &cols);
    let w = |i: usize| *widths.get(i).unwrap_or(&0) as usize;

    let rows: Vec<Row> = app
        .visible_images()
        .into_iter()
        .enumerate()
        .map(|(i, img)| {
            let reference = img.primary_reference();
            let info = app.image_update(img).cloned();
            let deferred = reference.as_ref().and_then(|r| app.deferred_days_left(r));
            let style = row_style(theme, i == app.selected());
            let update = match deferred {
                Some(days) => deferred_cell(theme, days, w(5), app.ascii()),
                None => update_cell(
                    theme,
                    info.as_ref(),
                    info.as_ref().is_some_and(|i| app.update_is_stale(i)),
                    w(5),
                    app.ascii(),
                ),
            };
            Row::new(vec![
                Cell::from(truncate_ellipsis(&img.short_name(), w(0), app.ascii())),
                Cell::from(Span::styled(
                    truncate_ellipsis(
                        &img.version
                            .clone()
                            .unwrap_or_else(|| glyph(app, "—", "-").to_string()),
                        w(1),
                        app.ascii(),
                    ),
                    Style::default().fg(theme.fg),
                )),
                Cell::from(Span::styled(
                    img.created_date(),
                    Style::default().fg(theme.dim),
                )),
                Cell::from(Span::styled(
                    truncate_ellipsis(&img.source_short(), w(3), app.ascii()),
                    Style::default().fg(theme.secondary),
                )),
                Cell::from(format_bytes(img.size)),
                Cell::from(update),
            ])
            .style(style)
        })
        .collect();

    let count = app.visible_images().len();
    let title = list_title(app, "Images", count, app.total_images());
    let table = Table::new(rows, cols)
        .header(header)
        .block(list_block(theme, &title));
    let offset = list_offset(app, count, area);
    let mut ts = TableState::default().with_offset(offset);
    f.render_stateful_widget(table, area, &mut ts);
    draw_list_scrollbar(f, area, count, offset, regions, base);
    record_rows(regions, area, count, offset, base);
    record_header(regions, area, &cols, Tab::Images, base);
    record_filter(regions, area, &title, base);
}

fn draw_containers(
    f: &mut Frame,
    app: &App,
    area: Rect,
    regions: &mut Vec<ClickRegion>,
    base: bool,
) {
    let theme = app.theme();
    let header = sort_header(app, Tab::Containers);
    let cols = [
        Constraint::Percentage(20),
        Constraint::Percentage(26),
        Constraint::Length(14),
        Constraint::Length(7),
        Constraint::Length(15),
        Constraint::Min(16),
    ];
    let widths = column_widths(area, &cols);
    let w = |i: usize| *widths.get(i).unwrap_or(&0) as usize;

    let rows: Vec<Row> = app
        .visible_container_rows()
        .into_iter()
        .enumerate()
        .map(|(i, row)| {
            let ContainerRow::Container(c) = row else {
                let ContainerRow::Project {
                    name,
                    count,
                    collapsed,
                } = row
                else {
                    unreachable!()
                };
                let marker = if collapsed {
                    glyph(app, "▸", ">")
                } else {
                    glyph(app, "▾", "v")
                };
                return Row::new(vec![
                    Cell::from(format!("{marker} {name} ({count})")),
                    Cell::from("Compose project"),
                    Cell::from(""),
                    Cell::from(""),
                    Cell::from(""),
                    Cell::from(""),
                ])
                .style(
                    row_style(theme, i == app.selected())
                        .add_modifier(Modifier::BOLD)
                        .fg(theme.accent),
                );
            };
            let display_name = match &c.compose_project {
                Some(_) => format!(
                    "  {} ({})",
                    c.compose_service.as_deref().unwrap_or(&c.name),
                    c.name
                ),
                None => c.display_name(),
            };
            let info = app.container_update(c).cloned();
            let deferred = app.deferred_days_left(&c.image);
            let (cpu, mem) = match app.stats().get(&c.id) {
                Some(s) => (
                    format!("{:.1}", s.cpu_percent),
                    format!("{} ({:.0}%)", format_bytes(s.mem_usage), s.mem_percent()),
                ),
                None => {
                    let dash = glyph(app, "—", "-").to_string();
                    (dash.clone(), dash)
                }
            };
            let state_style = if c.is_running() {
                Style::default().fg(theme.ok)
            } else {
                Style::default().fg(theme.dim)
            };
            let state_text = if c.status.is_empty() {
                c.state.clone()
            } else {
                c.status.clone()
            };
            let update = match deferred {
                Some(days) => deferred_cell(theme, days, w(5), app.ascii()),
                None => update_cell(
                    theme,
                    info.as_ref(),
                    info.as_ref().is_some_and(|i| app.update_is_stale(i)),
                    w(5),
                    app.ascii(),
                ),
            };
            Row::new(vec![
                Cell::from(truncate_ellipsis(&display_name, w(0), app.ascii())),
                Cell::from(truncate_ellipsis(&c.image, w(1), app.ascii())),
                Cell::from(Span::styled(
                    truncate_ellipsis(&state_text, w(2), app.ascii()),
                    state_style,
                )),
                Cell::from(cpu),
                Cell::from(mem),
                Cell::from(update),
            ])
            .style(row_style(theme, i == app.selected()))
        })
        .collect();

    let title = list_title(
        app,
        "Containers",
        app.visible_containers().len(),
        app.total_containers(),
    );
    let table = Table::new(rows, cols)
        .header(header)
        .block(list_block(theme, &title));
    let count = app.visible_container_rows().len();
    let offset = list_offset(app, count, area);
    let mut ts = TableState::default().with_offset(offset);
    f.render_stateful_widget(table, area, &mut ts);
    draw_list_scrollbar(f, area, count, offset, regions, base);
    record_rows(regions, area, count, offset, base);
    record_header(regions, area, &cols, Tab::Containers, base);
    record_filter(regions, area, &title, base);
}

/// Build a table header row whose active sort column shows a direction arrow.
fn sort_header(app: &App, tab: Tab) -> Row<'static> {
    let theme = app.theme();
    let (key, desc) = app.sort();
    let style = Style::default()
        .fg(theme.secondary)
        .add_modifier(Modifier::BOLD);
    let active = Style::default()
        .fg(theme.accent)
        .add_modifier(Modifier::BOLD);
    let cells: Vec<Cell> = SortKey::columns(tab)
        .iter()
        .map(|(label, k)| {
            if *k == key {
                let arrow = if desc {
                    glyph(app, "↓", "v")
                } else {
                    glyph(app, "↑", "^")
                };
                Cell::from(Span::styled(format!("{label} {arrow}"), active))
            } else {
                Cell::from(Span::styled(label.to_string(), style))
            }
        })
        .collect();
    Row::new(cells)
}

/// Record a clickable header region per column so clicking a header sorts by it.
fn record_header(
    regions: &mut Vec<ClickRegion>,
    area: Rect,
    constraints: &[Constraint],
    tab: Tab,
    base: bool,
) {
    if !base {
        return;
    }
    // The header row sits on the first line inside the block border.
    let inner = Rect {
        x: area.x + 1,
        y: area.y + 1,
        width: area.width.saturating_sub(2),
        height: 1,
    };
    let cells = Layout::horizontal(constraints).spacing(1).split(inner);
    for (rect, (_, key)) in cells.iter().zip(SortKey::columns(tab).iter()) {
        regions.push(ClickRegion {
            rect: *rect,
            target: ClickTarget::Header(*key),
        });
    }
}

/// Record a clickable region for each visible table row.
fn record_rows(
    regions: &mut Vec<ClickRegion>,
    area: Rect,
    count: usize,
    offset: usize,
    base: bool,
) {
    if !base {
        return;
    }
    // Inside the block border, a header row occupies the first line; data rows
    // follow. Visible data height = area height minus top border, header, bottom border.
    let visible = list_visible_rows(area);
    let width = area.width.saturating_sub(2);
    for i in 0..visible {
        let idx = offset + i;
        if idx >= count {
            break;
        }
        push_region(
            regions,
            area.x + 1,
            area.y + 2 + i as u16,
            width,
            ClickTarget::Row(idx),
        );
    }
}

/// Data rows visible inside a list block (top border + header + bottom border removed).
fn list_visible_rows(area: Rect) -> usize {
    area.height.saturating_sub(3) as usize
}

/// Compute and record the scroll offset that keeps the selection in view.
fn list_offset(app: &App, count: usize, area: Rect) -> usize {
    let visible = list_visible_rows(area);
    let sel = app.selected();
    let mut offset = app.list_offset();
    if sel < offset {
        offset = sel;
    } else if visible > 0 && sel >= offset + visible {
        offset = sel + 1 - visible;
    }
    offset = offset.min(count.saturating_sub(visible));
    app.set_list_offset(offset);
    offset
}

/// Draw a vertical scrollbar on the block's right border when the list overflows.
fn draw_list_scrollbar(
    f: &mut Frame,
    area: Rect,
    count: usize,
    offset: usize,
    regions: &mut Vec<ClickRegion>,
    interactive: bool,
) {
    let visible = list_visible_rows(area);
    if count <= visible {
        return;
    }
    let track = Rect {
        x: area.x,
        y: area.y + 1,
        width: area.width,
        height: area.height.saturating_sub(2),
    };
    let mut state = ScrollbarState::new(count).position(offset);
    let bar = Scrollbar::new(ScrollbarOrientation::VerticalRight)
        .begin_symbol(None)
        .end_symbol(None);
    f.render_stateful_widget(bar, track, &mut state);
    if interactive {
        let track_height = track.height.max(1) as usize;
        for row in 0..track_height {
            let position = if track_height == 1 {
                0
            } else {
                row * count.saturating_sub(1) / (track_height - 1)
            };
            push_region(
                regions,
                area.right().saturating_sub(1),
                track.y + row as u16,
                1,
                ClickTarget::ListScroll(position),
            );
        }
    }
}

fn record_filter(regions: &mut Vec<ClickRegion>, area: Rect, title: &str, interactive: bool) {
    if !interactive {
        return;
    }
    if let Some(byte) = title.find('/') {
        let x = area.x + 1 + title[..byte].width() as u16;
        push_region(
            regions,
            x,
            area.y,
            title[byte..].width() as u16,
            ClickTarget::Action(UiAction::Filter),
        );
    }
    if let Some(byte) = title.find("[x]") {
        let x = area.x + 1 + title[..byte].width() as u16;
        push_region(
            regions,
            x,
            area.y,
            3,
            ClickTarget::Action(UiAction::ClearFilter),
        );
    }
}

fn draw_space(
    f: &mut Frame,
    app: &App,
    area: Rect,
    regions: &mut Vec<ClickRegion>,
    interactive: bool,
) {
    let theme = app.theme();
    let block = list_block(theme, " Disk usage (docker system df) ");
    f.render_widget(block, area);

    let inner = Rect {
        x: area.x + 2,
        y: area.y + 1,
        width: area.width.saturating_sub(4),
        height: area.height.saturating_sub(2),
    };

    let Some(u) = app.usage() else {
        f.render_widget(
            Paragraph::new(glyph(app, "Loading…", "Loading..."))
                .style(Style::default().fg(theme.dim)),
            inner,
        );
        return;
    };

    let entries = [
        (
            "Images",
            u.images_total,
            u.images_reclaimable,
            u.images_count,
            u.images_active,
        ),
        (
            "Containers",
            u.containers_total,
            u.containers_reclaimable,
            u.containers_count,
            u.containers_active,
        ),
        (
            "Volumes",
            u.volumes_total,
            u.volumes_reclaimable,
            u.volumes_count,
            u.volumes_active,
        ),
        (
            "Build cache",
            u.build_cache_total,
            u.build_cache_reclaimable,
            u.build_cache_count,
            u.build_cache_active,
        ),
    ];

    // Reserve the last two rows of the inner area for the summary line.
    let split = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Min(1), Constraint::Length(2)])
        .split(inner);

    let header = Row::new(vec![
        "TYPE",
        "TOTAL",
        "RECLAIMABLE",
        "ITEMS (ACTIVE)",
        "RECLAIMABLE %",
    ])
    .style(
        Style::default()
            .fg(theme.secondary)
            .add_modifier(Modifier::BOLD),
    );

    let bar_width = 20usize;
    let rows: Vec<Row> = entries
        .iter()
        .map(|(label, total, reclaimable, count, active)| {
            let ratio = if *total > 0 {
                (*reclaimable as f64 / *total as f64).clamp(0.0, 1.0)
            } else {
                0.0
            };
            let filled = (ratio * bar_width as f64).round() as usize;
            let filled = filled.min(bar_width);
            let bar = Line::from(vec![
                Span::styled(
                    glyph(app, "█", "#").repeat(filled),
                    Style::default().fg(theme.warn),
                ),
                Span::styled(
                    glyph(app, "░", "-").repeat(bar_width - filled),
                    Style::default().fg(theme.dim),
                ),
                Span::styled(
                    format!(" {:>3.0}%", ratio * 100.0),
                    Style::default().fg(theme.dim),
                ),
            ]);
            Row::new(vec![
                Cell::from(Span::styled(
                    (*label).to_string(),
                    Style::default().fg(theme.fg),
                )),
                Cell::from(format_bytes(*total)),
                Cell::from(Span::styled(
                    format_bytes(*reclaimable),
                    Style::default().fg(theme.warn),
                )),
                Cell::from(format!("{count} ({active})")),
                Cell::from(bar),
            ])
        })
        .collect();

    let table = Table::new(
        rows,
        [
            Constraint::Length(12),
            Constraint::Length(11),
            Constraint::Length(12),
            Constraint::Length(14),
            Constraint::Min(20),
        ],
    )
    .header(header)
    .column_spacing(2);
    f.render_widget(table, split[0]);

    if interactive {
        let actions = [
            UiAction::PruneImages(true),
            UiAction::PruneContainers,
            UiAction::PruneVolumes,
            UiAction::PruneBuildCache,
        ];
        for (index, action) in actions.into_iter().enumerate() {
            push_region(
                regions,
                split[0].x,
                split[0].y + 1 + index as u16,
                split[0].width,
                ClickTarget::Action(action),
            );
        }
    }

    let summary = Paragraph::new(Line::from(vec![
        Span::styled("TOTAL RECLAIMABLE: ", Style::default().fg(theme.secondary)),
        Span::styled(
            format_bytes(u.total_reclaimable()),
            Style::default().fg(theme.warn).add_modifier(Modifier::BOLD),
        ),
        Span::styled("   press ", Style::default().fg(theme.dim)),
        Span::styled("p", Style::default().fg(theme.accent)),
        Span::styled(" to prune", Style::default().fg(theme.dim)),
    ]));
    f.render_widget(summary, split[1]);
    if interactive {
        push_region(
            regions,
            split[1].x,
            split[1].y,
            split[1].width,
            ClickTarget::Action(UiAction::OpenPrune),
        );
    }
}

fn draw_footer(f: &mut Frame, app: &App, area: Rect, regions: &mut Vec<ClickRegion>, base: bool) {
    let theme = app.theme();
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Length(1), Constraint::Length(1)])
        .split(area);

    // Status line, with a persistent select-mode badge.
    let (status_label, status_color) = match app.status_severity() {
        StatusSeverity::Info => ("INFO", theme.accent),
        StatusSeverity::Success => ("OK", theme.ok),
        StatusSeverity::Warning => ("WARN", theme.warn),
        StatusSeverity::Error => ("ERROR", theme.err),
    };
    let mut status_spans = vec![Span::styled(
        format!(" {status_label} "),
        Style::default()
            .fg(status_color)
            .add_modifier(Modifier::BOLD),
    )];
    if app.select_mode() {
        status_spans.push(Span::styled(
            "[SELECT] ",
            Style::default().fg(theme.warn).add_modifier(Modifier::BOLD),
        ));
    }
    status_spans.push(Span::styled(
        ascii_text(app.status_message(), app.ascii()),
        Style::default().fg(status_color),
    ));
    f.render_widget(Paragraph::new(Line::from(status_spans)), chunks[0]);
    if base {
        push_region(
            regions,
            chunks[0].x,
            chunks[0].y,
            chunks[0].width,
            ClickTarget::Action(UiAction::DismissStatus),
        );
    }

    // Leading (tab-specific) shortcuts, plus a pinned tail that is always shown.
    let mut head: Vec<(&str, UiAction)> = vec![
        ("q quit", UiAction::Quit),
        (": palette", UiAction::OpenPalette),
        ("u check", UiAction::CheckSelected),
        ("U all", UiAction::CheckAll),
        (glyph(app, "⏎ details", "Enter details"), UiAction::Details),
    ];
    match app.tab() {
        Tab::Containers => head.extend([
            ("a apply", UiAction::Apply),
            ("A all", UiAction::ApplyAll),
            ("i info", UiAction::Info),
            ("s start/stop", UiAction::StartStop),
            ("R restart", UiAction::Restart),
            ("P pause", UiAction::Pause),
            ("K kill", UiAction::Kill),
            ("N rename", UiAction::Rename),
            ("L logs", UiAction::Logs),
            ("w changelog", UiAction::Changelog),
            ("x rm", UiAction::Remove),
            ("d defer", UiAction::Defer),
            ("/ filter", UiAction::Filter),
            ("p prune", UiAction::OpenPrune),
        ]),
        Tab::Images => head.extend([
            ("a pull", UiAction::Pull),
            ("i info", UiAction::Info),
            ("w changelog", UiAction::Changelog),
            ("d defer", UiAction::Defer),
            ("x rm", UiAction::Remove),
            ("/ filter", UiAction::Filter),
            ("p prune", UiAction::OpenPrune),
        ]),
        Tab::Space => head.extend([
            ("p prune", UiAction::OpenPrune),
            ("r refresh", UiAction::Refresh),
        ]),
    }
    let mut tail: Vec<(&str, UiAction)> = Vec::new();
    if app.multi_host() {
        tail.push(("h host", UiAction::NextHost));
    }
    tail.extend([
        ("o sort", UiAction::CycleSort),
        ("y select", UiAction::ToggleMouse),
        ("T theme", UiAction::CycleTheme),
        ("? help", UiAction::Help),
    ]);

    let sep = glyph(app, " · ", " | ");
    let sep_w = sep.width() as u16;
    let seg_w = |s: &str| s.width() as u16;
    let tail_w: u16 = tail.iter().map(|(l, _)| sep_w + seg_w(l)).sum();
    let ell_w = sep_w + 1;

    let y = chunks[1].y;
    let max_x = chunks[1].x + chunks[1].width;
    let mut x = chunks[1].x;
    let mut spans: Vec<Span> = Vec::new();
    let mut truncated = false;

    for (i, (label, action)) in head.iter().enumerate() {
        let lead = if i > 0 { sep_w } else { 0 };
        let reserve = tail_w + if i + 1 < head.len() { ell_w } else { 0 };
        if x + lead + seg_w(label) + reserve > max_x {
            truncated = true;
            break;
        }
        if i > 0 {
            spans.push(Span::styled(sep, Style::default().fg(theme.border)));
            x += sep_w;
        }
        let (key, description) = label.split_once(' ').unwrap_or((label, ""));
        spans.push(Span::styled(
            key,
            Style::default()
                .fg(theme.accent)
                .add_modifier(Modifier::BOLD),
        ));
        if !description.is_empty() {
            spans.push(Span::styled(
                format!(" {description}"),
                Style::default().fg(theme.dim),
            ));
        }
        if base {
            push_region(regions, x, y, seg_w(label), ClickTarget::Action(*action));
        }
        x += seg_w(label);
    }

    if truncated {
        spans.push(Span::styled(sep, Style::default().fg(theme.border)));
        x += sep_w;
        spans.push(Span::styled(
            glyph(app, "…", ">"),
            Style::default().fg(theme.dim),
        ));
        if base {
            push_region(regions, x, y, 1, ClickTarget::Action(UiAction::OpenPalette));
        }
        x += 1;
    }

    for (label, action) in tail.iter() {
        if x + sep_w + seg_w(label) > max_x {
            break;
        }
        spans.push(Span::styled(sep, Style::default().fg(theme.border)));
        x += sep_w;
        let (key, description) = label.split_once(' ').unwrap_or((label, ""));
        spans.push(Span::styled(
            key,
            Style::default()
                .fg(theme.accent)
                .add_modifier(Modifier::BOLD),
        ));
        if !description.is_empty() {
            spans.push(Span::styled(
                format!(" {description}"),
                Style::default().fg(theme.dim),
            ));
        }
        if base {
            push_region(regions, x, y, seg_w(label), ClickTarget::Action(*action));
        }
        x += seg_w(label);
    }
    f.render_widget(Paragraph::new(Line::from(spans)), chunks[1]);
}

// ── Overlays ───────────────────────────────────────────────────────────────

fn draw_help(f: &mut Frame, app: &App, regions: &mut Vec<ClickRegion>) {
    let theme = app.theme();
    let lines = help_lines(theme, app.ascii());
    let area = centered_rect_lines(80, lines.len() as u16 + 2, f.area());
    f.render_widget(Clear, area);
    push_overlay_backdrop(regions, area);
    render_scroll_box(f, app, area, "Help", &lines, regions);
}

/// The help overlay's content lines (kept in sync with the key bindings).
fn help_lines(theme: &crate::theme::Theme, ascii: bool) -> Vec<Line<'static>> {
    let head = Style::default()
        .fg(theme.accent)
        .add_modifier(Modifier::BOLD);
    vec![
        Line::from(Span::styled(
            if ascii {
                "DockerSmith - keys"
            } else {
                "DockerSmith — keys"
            },
            head,
        )),
        Line::from(""),
        Line::from(Span::styled("Mouse", head)),
        Line::from("  click row        select; click again for details"),
        Line::from("  click header     sort; click again to reverse"),
        Line::from("  wheel / drag     navigate lists and scroll views"),
        Line::from("  click outside    close a non-destructive overlay"),
        Line::from(""),
        Line::from(if ascii {
            "  Tab / 1-3      switch tab (Images | Containers | Space)"
        } else {
            "  ⇥ / 1-3        switch tab (Images · Containers · Space)"
        }),
        Line::from(if ascii {
            "  up/down / j k  move selection"
        } else {
            "  ↑↓ / j k       move selection"
        }),
        Line::from("  g / G          jump to top / bottom"),
        Line::from("  r              refresh"),
        Line::from("  u / U          check update (selected / all)"),
        Line::from("  c              cancel running update checks"),
        Line::from(if ascii {
            "  Enter          update details (versions, dates, changelog)"
        } else {
            "  ⏎              update details (versions, dates, changelog)"
        }),
        Line::from("  a              pull image / apply container update"),
        Line::from("  s / R          start-stop / restart container"),
        Line::from("  P / K          pause-resume / kill container"),
        Line::from("  E              open interactive container shell"),
        Line::from("  e / B          run command / attach to container"),
        Line::from("  M              show Compose service update commands"),
        Line::from("  On a Compose header: Enter collapse · u check project · M commands"),
        Line::from("  Images: t tag · v push · C copy reference"),
        Line::from("  N              rename container"),
        Line::from("  L / w          logs / changelog"),
        Line::from("  x              remove selected image / container"),
        Line::from("  d              defer update 30 days (toggle)"),
        Line::from("  p              prune menu"),
        Line::from("  o / O          cycle sort column / reverse direction"),
        Line::from("  y              select mode (mouse off, so you can copy text)"),
        Line::from("  T              cycle theme"),
        Line::from("  : / Ctrl-P     command palette"),
        Line::from("  ? / Esc        help / close overlay"),
        Line::from("  q / Ctrl-C     quit"),
        Line::from(""),
        Line::from(Span::styled(
            "  In logs: f follow · / search · t timestamps · navigation scrolls",
            Style::default().fg(theme.dim),
        )),
    ]
}

/// Render `lines` inside `area` with the shared overlay scroll state, clamping the
/// offset to a full last page and showing a `[shown/total]` indicator when clipped.
fn render_scroll_box(
    f: &mut Frame,
    app: &App,
    area: Rect,
    title: &str,
    lines: &[Line<'static>],
    regions: &mut Vec<ClickRegion>,
) {
    let theme = app.theme();
    let inner_width = area.width.saturating_sub(2).max(1) as usize;
    let mut visual_lines = Vec::new();
    for line in lines {
        let mut row = Vec::new();
        let mut row_width = 0;
        for span in &line.spans {
            let mut chunk = String::new();
            for character in span.content.chars() {
                let character_width =
                    unicode_width::UnicodeWidthChar::width(character).unwrap_or(0);
                if row_width + character_width > inner_width && row_width > 0 {
                    if !chunk.is_empty() {
                        row.push(Span::styled(std::mem::take(&mut chunk), span.style));
                    }
                    visual_lines.push(Line::from(std::mem::take(&mut row)));
                    row_width = 0;
                }
                let rendered = ascii_text(&character.to_string(), app.ascii());
                chunk.push_str(&rendered);
                row_width += rendered.width();
            }
            if !chunk.is_empty() {
                row.push(Span::styled(chunk, span.style));
            }
        }
        visual_lines.push(Line::from(row));
    }
    let visible = area.height.saturating_sub(2) as usize;
    let max_start = visual_lines.len().saturating_sub(visible);
    let start = app.overlay_scroll().min(max_start);
    app.set_overlay_scroll(start);
    let shown: Vec<Line> = visual_lines
        .iter()
        .skip(start)
        .take(visible)
        .cloned()
        .collect();
    let title = if visual_lines.len() > visible {
        format!(
            " {title}  [{}/{}] ",
            (start + visible).min(visual_lines.len()),
            visual_lines.len()
        )
    } else {
        format!(" {title} ")
    };
    let p = Paragraph::new(shown)
        .block(overlay_block(theme, &title))
        .wrap(Wrap { trim: false });
    f.render_widget(p, area);
    if visual_lines.len() > visible {
        let track = Rect {
            x: area.right().saturating_sub(1),
            y: area.y + 1,
            width: 1,
            height: area.height.saturating_sub(2),
        };
        let mut state = ScrollbarState::new(visual_lines.len()).position(start);
        f.render_stateful_widget(
            Scrollbar::new(ScrollbarOrientation::VerticalRight)
                .begin_symbol(None)
                .end_symbol(None),
            track,
            &mut state,
        );
        let track_height = track.height.max(1) as usize;
        for row in 0..track_height {
            let position = if track_height == 1 {
                0
            } else {
                row * max_start / (track_height - 1)
            };
            push_region(
                regions,
                track.x,
                track.y + row as u16,
                1,
                ClickTarget::OverlayScroll(position),
            );
        }
    }
}

fn draw_prune_menu(f: &mut Frame, app: &App, regions: &mut Vec<ClickRegion>) {
    let theme = app.theme();
    let reclaimable = app
        .usage()
        .map(|u| format_bytes(u.total_reclaimable()))
        .unwrap_or_else(|| "?".to_string());
    // (label, action) for each selectable prune option, in display order.
    let options = [
        ("  i   dangling images", UiAction::PruneImages(false)),
        ("  I   ALL unused images", UiAction::PruneImages(true)),
        ("  c   stopped containers", UiAction::PruneContainers),
        ("  v   unused volumes", UiAction::PruneVolumes),
        ("  b   build cache", UiAction::PruneBuildCache),
        ("  a   everything unused", UiAction::PruneAll),
    ];
    let mut text = vec![
        Line::from(Span::styled(
            format!("Prune — up to {reclaimable} reclaimable"),
            Style::default().fg(theme.warn).add_modifier(Modifier::BOLD),
        )),
        Line::from(""),
    ];
    for (label, _) in &options {
        text.push(Line::from(*label));
    }
    text.push(Line::from(""));
    text.push(Line::from(Span::styled(
        "  Esc  cancel",
        Style::default().fg(theme.dim),
    )));

    let area = centered_rect(50, 45, f.area());
    f.render_widget(Clear, area);
    push_overlay_backdrop(regions, area);
    f.render_widget(
        Paragraph::new(text).block(overlay_block(theme, " Prune ")),
        area,
    );

    // Options begin after the title + blank line, inside the top border.
    let first_y = area.y + 1 + 2;
    let width = area.width.saturating_sub(2);
    for (i, (_, action)) in options.iter().enumerate() {
        push_region(
            regions,
            area.x + 1,
            first_y + i as u16,
            width,
            ClickTarget::Action(*action),
        );
    }
}

fn draw_palette(f: &mut Frame, app: &App, regions: &mut Vec<ClickRegion>) {
    let theme = app.theme();
    let matches = app.palette_matches();
    let area = centered_rect(60, 60, f.area());
    let capacity = area.height.saturating_sub(4).max(1) as usize;
    let start = app
        .palette_index()
        .saturating_add(1)
        .saturating_sub(capacity)
        .min(matches.len().saturating_sub(capacity));
    let end = matches.len().min(start + capacity);
    let mut lines: Vec<Line> = Vec::new();
    lines.push(Line::from(vec![
        Span::styled("› ", Style::default().fg(theme.accent)),
        Span::styled(
            app.palette_query().to_string(),
            Style::default().fg(theme.fg).add_modifier(Modifier::BOLD),
        ),
        Span::styled(glyph(app, "▏", "|"), Style::default().fg(theme.accent)),
    ]));
    lines.push(Line::from(""));
    for (i, (label, _)) in matches.iter().enumerate().take(end).skip(start) {
        let style = if i == app.palette_index() {
            Style::default()
                .fg(theme.accent)
                .add_modifier(Modifier::REVERSED | Modifier::BOLD)
        } else {
            Style::default().fg(theme.fg)
        };
        lines.push(Line::from(Span::styled(format!("  {label}"), style)));
    }
    if matches.is_empty() {
        lines.push(Line::from(Span::styled(
            "  (no matching commands)",
            Style::default().fg(theme.dim),
        )));
    }
    f.render_widget(Clear, area);
    push_overlay_backdrop(regions, area);
    let title = if matches.is_empty() {
        " Command palette ".to_string()
    } else {
        format!(
            " Command palette  [{}/{}] ",
            app.palette_index() + 1,
            matches.len()
        )
    };
    f.render_widget(
        Paragraph::new(lines).block(overlay_block(theme, &title)),
        area,
    );

    // The list starts after the query line + blank line, inside the top border.
    let first_y = area.y + 1 + 2;
    let width = area.width.saturating_sub(2);
    for i in start..end {
        push_region(
            regions,
            area.x + 1,
            first_y + (i - start) as u16,
            width,
            ClickTarget::Action(UiAction::PaletteItem(i)),
        );
    }
}

fn draw_confirm(f: &mut Frame, app: &App, action: &ConfirmAction, regions: &mut Vec<ClickRegion>) {
    let theme = app.theme();
    let desc = match action {
        ConfirmAction::RemoveContainer(_, name) => format!("Remove container '{name}'?"),
        ConfirmAction::RemoveImage(_, name) => format!("Remove image '{name}'?"),
        ConfirmAction::KillContainer(_, name) => format!("Kill container '{name}' immediately?"),
        ConfirmAction::PruneImages(false) => "Prune dangling images?".to_string(),
        ConfirmAction::PruneImages(true) => "Prune ALL unused images?".to_string(),
        ConfirmAction::PruneContainers => "Prune all stopped containers?".to_string(),
        ConfirmAction::PruneVolumes => {
            "Prune all unused volumes?\nThis permanently deletes their data.".to_string()
        }
        ConfirmAction::PruneBuildCache => "Prune the build cache?".to_string(),
        ConfirmAction::PruneAll => {
            "Prune EVERYTHING unused — including volumes?\nThis permanently deletes unused volume data.".to_string()
        }
        ConfirmAction::ApplyUpdate(_, image) => {
            format!("Pull {image} and recreate this container?\n(preserves volumes, ports, env, and networks)")
        }
        ConfirmAction::ApplyAll(queue) => {
            let n = queue.len();
            format!("Apply updates to {n} container(s)?\nEach is pulled and recreated in turn.")
        }
    };
    let destructive = action.is_destructive();
    // Buttons keep the same positions (Yes left, No right) so click regions stay
    // fixed; for destructive actions the default is No, shown by emphasis + hint.
    let (yes_style, no_style) = if destructive {
        (
            Style::default().fg(theme.dim),
            Style::default()
                .fg(theme.ok)
                .add_modifier(Modifier::BOLD | Modifier::UNDERLINED),
        )
    } else {
        (
            Style::default().fg(theme.ok).add_modifier(Modifier::BOLD),
            Style::default().fg(theme.err).add_modifier(Modifier::BOLD),
        )
    };
    let mut text: Vec<Line> = desc
        .lines()
        .map(|l| {
            Line::from(Span::styled(
                l.to_string(),
                Style::default().fg(theme.fg).add_modifier(Modifier::BOLD),
            ))
        })
        .collect();
    let desc_lines = text.len() as u16;
    text.push(Line::from(""));
    text.push(Line::from(vec![
        Span::styled("[ Yes ]", yes_style),
        Span::raw("      "),
        Span::styled("[ No ]", no_style),
    ]));
    if destructive {
        text.push(Line::from(""));
        text.push(Line::from(Span::styled(
            "Enter/Esc = No · press y to confirm",
            Style::default().fg(theme.dim),
        )));
    }
    let area = centered_rect(56, 26, f.area());
    f.render_widget(Clear, area);
    push_overlay_backdrop(regions, area);
    f.render_widget(
        Paragraph::new(text)
            .alignment(Alignment::Center)
            .block(overlay_block(theme, " Confirm ")),
        area,
    );

    // Clickable Yes/No buttons on the button row (after the description + blank line).
    let btn_y = area.y + 1 + desc_lines + 1;
    let center = area.x + area.width / 2;
    push_region(
        regions,
        center.saturating_sub(10),
        btn_y,
        7,
        ClickTarget::Action(UiAction::ConfirmYes),
    );
    push_region(
        regions,
        center + 3,
        btn_y,
        6,
        ClickTarget::Action(UiAction::ConfirmNo),
    );
}

/// A single-line text-input overlay (e.g. pinning a changelog source).
fn draw_input(f: &mut Frame, app: &App, regions: &mut Vec<ClickRegion>) {
    let theme = app.theme();
    let cursor_byte = app
        .input_buffer()
        .char_indices()
        .nth(app.input_cursor())
        .map(|(byte, _)| byte)
        .unwrap_or(app.input_buffer().len());
    let before = &app.input_buffer()[..cursor_byte];
    let rest = &app.input_buffer()[cursor_byte..];
    let mut rest_chars = rest.chars();
    let cursor = rest_chars
        .next()
        .map_or_else(|| " ".to_string(), |character| character.to_string());
    let after = rest_chars.as_str();
    let lines = vec![
        Line::from(Span::styled(
            app.input_prompt().to_string(),
            Style::default().fg(theme.secondary),
        )),
        Line::from(""),
        Line::from(vec![
            Span::styled("› ", Style::default().fg(theme.accent)),
            Span::styled(
                before.to_string(),
                Style::default().fg(theme.fg).add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                cursor,
                Style::default()
                    .fg(theme.fg)
                    .add_modifier(Modifier::REVERSED | Modifier::BOLD),
            ),
            Span::styled(after.to_string(), Style::default().fg(theme.fg)),
        ]),
        Line::from(""),
        Line::from(vec![
            Span::styled(
                "[ Save ]",
                Style::default().fg(theme.ok).add_modifier(Modifier::BOLD),
            ),
            Span::raw("    "),
            Span::styled("[ Cancel ]", Style::default().fg(theme.err)),
            Span::styled("    empty clears", Style::default().fg(theme.dim)),
        ]),
    ];
    let area = centered_rect_lines(60, lines.len() as u16 + 2, f.area());
    f.render_widget(Clear, area);
    push_overlay_backdrop(regions, area);
    f.render_widget(
        Paragraph::new(lines).block(overlay_block(theme, " Input ")),
        area,
    );
    let button_y = area.y + 5;
    push_region(
        regions,
        area.x + 1,
        button_y,
        8,
        ClickTarget::Action(UiAction::CommitInput),
    );
    push_region(
        regions,
        area.x + 13,
        button_y,
        10,
        ClickTarget::Action(UiAction::CancelInput),
    );
}

fn draw_logs(f: &mut Frame, app: &App, regions: &mut Vec<ClickRegion>) {
    let area = centered_rect(84, 80, f.area());
    f.render_widget(Clear, area);
    push_overlay_backdrop(regions, area);
    let chunks = Layout::vertical([Constraint::Min(1), Constraint::Length(1)]).split(area);
    let mut title = app.overlay_title().to_string();
    if app.log_follow() {
        title.push_str(" · following");
    }
    if !app.log_query().is_empty() {
        title.push_str(&format!(" · /{}", app.log_query()));
    }
    render_scroll_box(f, app, chunks[0], &title, app.overlay_view(), regions);
    let footer = " f follow · t timestamps · / search · Esc close ";
    f.render_widget(
        Paragraph::new(footer).style(Style::default().fg(app.theme().dim)),
        chunks[1],
    );
    let actions = [
        ("f follow", UiAction::ToggleLogFollow),
        ("t timestamps", UiAction::ToggleLogTimestamps),
        ("/ search", UiAction::SearchLogs),
        ("Esc close", UiAction::CloseOverlay),
    ];
    for (label, action) in actions {
        if let Some(byte) = footer.find(label) {
            push_region(
                regions,
                chunks[1].x + footer[..byte].width() as u16,
                chunks[1].y,
                label.width() as u16,
                ClickTarget::Action(action),
            );
        }
    }
}

fn draw_scroll_overlay(f: &mut Frame, app: &App, regions: &mut Vec<ClickRegion>) {
    let area = centered_rect(84, 80, f.area());
    f.render_widget(Clear, area);
    push_overlay_backdrop(regions, area);
    let title = if app.overlay_title().is_empty() {
        "View".to_string()
    } else {
        app.overlay_title().to_string()
    };
    render_scroll_box(f, app, area, &title, app.overlay_view(), regions);
}

fn draw_host_picker(f: &mut Frame, app: &App, regions: &mut Vec<ClickRegion>) {
    let area = centered_rect(84, 80, f.area());
    f.render_widget(Clear, area);
    push_overlay_backdrop(regions, area);
    render_scroll_box(f, app, area, "Docker hosts", app.overlay_view(), regions);

    let visible = area.height.saturating_sub(2) as usize;
    let start = app
        .overlay_scroll()
        .min(app.host_count().saturating_sub(visible));
    for index in start..app.host_count().min(start + visible) {
        push_region(
            regions,
            area.x + 1,
            area.y + 1 + (index - start) as u16,
            area.width.saturating_sub(3),
            ClickTarget::Host(index),
        );
    }
}

// ── Helpers ──────────────────────────────────────────────────────────────

fn list_block(theme: &crate::theme::Theme, title: &str) -> Block<'static> {
    Block::default()
        .borders(Borders::ALL)
        .border_style(Style::default().fg(theme.border))
        .title(Span::styled(
            title.to_string(),
            Style::default().fg(theme.secondary),
        ))
}

fn overlay_block(theme: &crate::theme::Theme, title: &str) -> Block<'static> {
    Block::default()
        .borders(Borders::ALL)
        .border_style(Style::default().fg(theme.accent))
        .title(Span::styled(
            title.to_string(),
            Style::default()
                .fg(theme.accent)
                .add_modifier(Modifier::BOLD),
        ))
}

fn row_style(theme: &crate::theme::Theme, selected: bool) -> Style {
    if selected {
        Style::default()
            .fg(theme.accent)
            .add_modifier(Modifier::REVERSED | Modifier::BOLD)
    } else {
        Style::default().fg(theme.fg)
    }
}

fn update_cell(
    theme: &crate::theme::Theme,
    info: Option<&UpdateInfo>,
    stale: bool,
    width: usize,
    ascii: bool,
) -> Line<'static> {
    let Some(info) = info else {
        return Line::from(Span::styled("-", Style::default().fg(theme.dim)));
    };
    let (text, color) = if stale {
        let age = info
            .checked_at
            .map(crate::util::format_relative)
            .unwrap_or_else(|| "unknown age".to_string());
        (format!("stale · {age}"), theme.dim)
    } else {
        match &info.status {
            UpdateStatus::UpdateAvailable => (
                info.transition()
                    .map(|t| compact_transition(&t))
                    .unwrap_or_else(|| "UPDATE".to_string()),
                theme.warn,
            ),
            UpdateStatus::UpToDate => (
                info.latest_label()
                    .map(|v| format!("up to date ({v})"))
                    .unwrap_or_else(|| "up to date".to_string()),
                theme.ok,
            ),
            UpdateStatus::Checking => ("checking…".to_string(), theme.dim),
            UpdateStatus::LocalOnly => ("local build".to_string(), theme.dim),
            UpdateStatus::ComparisonUnavailable => ("no local digest".to_string(), theme.dim),
            UpdateStatus::Error(_) => ("error".to_string(), theme.err),
        }
    };
    Line::from(Span::styled(
        truncate_ellipsis(&ascii_text(&text, ascii), width, ascii),
        Style::default().fg(color),
    ))
}

/// A "deferred (Nd)" badge shown in place of the update column for a deferral.
fn deferred_cell(
    theme: &crate::theme::Theme,
    days: i64,
    width: usize,
    ascii: bool,
) -> Line<'static> {
    Line::from(Span::styled(
        truncate_ellipsis(&format!("deferred ({days}d)"), width, ascii),
        Style::default()
            .fg(theme.dim)
            .add_modifier(Modifier::ITALIC),
    ))
}

/// Truncate `s` to `width` display columns, adding an ellipsis when clipped.
fn truncate_ellipsis(s: &str, width: usize, ascii: bool) -> String {
    if width == 0 {
        return String::new();
    }
    let count = s.width();
    if count <= width {
        return s.to_string();
    }
    if width == 1 {
        return if ascii { "." } else { "…" }.to_string();
    }
    let mut used = 0;
    let mut out = String::new();
    for character in s.chars() {
        let character_width = character.width().unwrap_or(0);
        if used + character_width > width - 1 {
            break;
        }
        out.push(character);
        used += character_width;
    }
    out.push(if ascii { '.' } else { '…' });
    out
}

fn ascii_text(value: &str, ascii: bool) -> String {
    if !ascii {
        return value.to_string();
    }
    value
        .replace('—', "-")
        .replace('…', "...")
        .replace('→', "->")
        .replace('✔', "[x]")
        .replace('✖', "[!]")
        .replace('⚠', "!")
        .replace('○', "[ ]")
        .replace('◐', "[~]")
        .replace('▸', ">")
        .replace('▾', "v")
        .replace('▏', "|")
        .replace('↑', "^")
        .replace('↓', "v")
        .replace('█', "#")
        .replace('░', "-")
        .replace('·', "|")
}

/// A list block title, showing the filter and filtered/total counts when active.
fn list_title(app: &App, name: &str, shown: usize, total: usize) -> String {
    if app.filter().is_empty() {
        format!(" {name} ({total}) ")
    } else {
        let cursor = if app.filter_active() {
            glyph(app, "▏", "|")
        } else {
            ""
        };
        format!(" {name} ({shown}/{total}) · /{}{cursor} [x] ", app.filter())
    }
}

/// The actual rendered width of each column for a list table.
fn column_widths(area: Rect, constraints: &[Constraint]) -> Vec<u16> {
    let inner = Rect {
        x: area.x + 1,
        y: area.y + 1,
        width: area.width.saturating_sub(2),
        height: 1,
    };
    Layout::horizontal(constraints)
        .spacing(1)
        .split(inner)
        .iter()
        .map(|r| r.width)
        .collect()
}

/// Trim the year from `YYYY-MM-DD` tokens so date transitions fit narrow cells.
fn compact_transition(s: &str) -> String {
    s.split(' ')
        .map(|tok| {
            let b = tok.as_bytes();
            let is_iso_date = b.len() == 10
                && b.iter().enumerate().all(|(i, &c)| {
                    if i == 4 || i == 7 {
                        c == b'-'
                    } else {
                        c.is_ascii_digit()
                    }
                });
            if is_iso_date {
                tok[5..].to_string()
            } else {
                tok.to_string()
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// The update-details overlay: current vs latest version/date plus changelog link.
fn draw_update_details(f: &mut Frame, app: &App, regions: &mut Vec<ClickRegion>) {
    let theme = app.theme();
    let area = centered_rect(66, 55, f.area());
    f.render_widget(Clear, area);
    push_overlay_backdrop(regions, area);

    let Some((image, info)) = app.selected_update() else {
        f.render_widget(
            Paragraph::new("No image selected.").block(overlay_block(theme, " Update details ")),
            area,
        );
        return;
    };
    let label = |s: &str| Span::styled(format!("{s:<10}"), Style::default().fg(theme.secondary));
    let val = |s: String, c: ratatui::style::Color| Span::styled(s, Style::default().fg(c));
    let dash = glyph(app, "—", "-").to_string();

    let mut lines: Vec<Line> = Vec::new();
    lines.push(Line::from(Span::styled(
        image.clone(),
        Style::default()
            .fg(theme.accent)
            .add_modifier(Modifier::BOLD),
    )));
    lines.push(Line::from(""));

    match info {
        None => {
            lines.push(Line::from(Span::styled(
                "Not checked yet — press u to check for updates.",
                Style::default().fg(theme.dim),
            )));
        }
        Some(info) => {
            let status_span = match &info.status {
                UpdateStatus::UpdateAvailable => val("UPDATE AVAILABLE".to_string(), theme.warn),
                UpdateStatus::UpToDate => val("up to date".to_string(), theme.ok),
                UpdateStatus::Checking => val("checking…".to_string(), theme.dim),
                UpdateStatus::LocalOnly => {
                    val("locally built (no registry image)".to_string(), theme.dim)
                }
                UpdateStatus::ComparisonUnavailable => val(
                    "registry resolved; local digest unavailable".to_string(),
                    theme.dim,
                ),
                UpdateStatus::Error(e) => val(format!("error: {e}"), theme.err),
            };
            lines.push(Line::from(vec![label("status"), status_span]));
            if let Some(checked) = info.checked_at {
                lines.push(Line::from(vec![
                    label("checked"),
                    Span::styled(
                        crate::util::format_relative(checked),
                        Style::default().fg(theme.dim),
                    ),
                ]));
            }
            lines.push(Line::from(""));

            lines.push(Line::from(vec![
                label("current"),
                val(
                    info.current_version.clone().unwrap_or_else(|| dash.clone()),
                    theme.fg,
                ),
                Span::styled(
                    format!(
                        "   ({})",
                        info.current_date.clone().unwrap_or_else(|| dash.clone())
                    ),
                    Style::default().fg(theme.dim),
                ),
            ]));
            lines.push(Line::from(vec![
                label("latest"),
                val(
                    info.latest_version.clone().unwrap_or_else(|| dash.clone()),
                    if info.status == UpdateStatus::UpdateAvailable {
                        theme.warn
                    } else {
                        theme.fg
                    },
                ),
                Span::styled(
                    format!(
                        "   ({})",
                        info.latest_date.clone().unwrap_or_else(|| dash.clone())
                    ),
                    Style::default().fg(theme.dim),
                ),
            ]));
            if let Some(digest) = &info.remote_digest {
                lines.push(Line::from(vec![
                    label("digest"),
                    Span::styled(digest.clone(), Style::default().fg(theme.secondary)),
                ]));
            }
            if let (Some(current), Some(remote)) = (info.current_size, info.remote_size) {
                let delta = remote.saturating_sub(current);
                let sign = if delta >= 0 { "+" } else { "-" };
                lines.push(Line::from(vec![
                    label("size"),
                    val(
                        format!(
                            "{} → {} ({sign}{})",
                            format_bytes(current),
                            format_bytes(remote),
                            format_bytes(delta.abs())
                        ),
                        theme.fg,
                    ),
                ]));
            }
            lines.push(Line::from(""));

            match &info.changelog_repo {
                Some(repo) => {
                    let suffix = if app.changelog_is_pinned(&image) {
                        ""
                    } else {
                        " (guess)"
                    };
                    lines.push(Line::from(vec![
                        label("changelog"),
                        val(format!("github.com/{repo}{suffix}"), theme.accent),
                    ]));
                    lines.push(Line::from(Span::styled(
                        "  w: fetch notes · e: set source",
                        Style::default().fg(theme.dim),
                    )));
                }
                None => {
                    lines.push(Line::from(vec![
                        label("changelog"),
                        val("not set".to_string(), theme.dim),
                    ]));
                    lines.push(Line::from(Span::styled(
                        "  press e to set a changelog source",
                        Style::default().fg(theme.dim),
                    )));
                }
            }
        }
    }

    lines.push(Line::from(""));
    let footer_text = "  u recheck · w changelog · e source · Esc close";
    lines.push(Line::from(Span::styled(
        footer_text,
        Style::default().fg(theme.dim),
    )));

    let footer_row = area.y + 1 + (lines.len() as u16).saturating_sub(1);
    f.render_widget(
        Paragraph::new(lines)
            .block(overlay_block(theme, " Update details "))
            .wrap(Wrap { trim: false }),
        area,
    );

    // Clickable action words, positioned from the actual footer text (column, not
    // byte, offsets) so edits to the text keep the hit regions aligned.
    let base_x = area.x + 1;
    let col_of = |needle: &str| {
        footer_text
            .find(needle)
            .map(|b| base_x + footer_text[..b].width() as u16)
    };
    if let Some(x) = col_of("u recheck") {
        push_region(
            regions,
            x,
            footer_row,
            9,
            ClickTarget::Action(UiAction::CheckSelected),
        );
    }
    if let Some(x) = col_of("w changelog") {
        push_region(
            regions,
            x,
            footer_row,
            11,
            ClickTarget::Action(UiAction::Changelog),
        );
    }
    if let Some(x) = col_of("e source") {
        push_region(
            regions,
            x,
            footer_row,
            8,
            ClickTarget::Action(UiAction::EditChangelogSource),
        );
    }
    if let Some(x) = col_of("Esc close") {
        push_region(
            regions,
            x,
            footer_row,
            9,
            ClickTarget::Action(UiAction::CloseOverlay),
        );
    }
}

/// The live progress overlay for an in-flight container update.
fn draw_apply_progress(f: &mut Frame, app: &App, regions: &mut Vec<ClickRegion>) {
    let theme = app.theme();
    let Some(a) = app.apply() else {
        return;
    };
    let area = centered_rect(70, 76, f.area());
    f.render_widget(Clear, area);
    push_overlay_backdrop(regions, area);

    let mut lines: Vec<Line> = Vec::new();
    lines.push(Line::from(Span::styled(
        a.title.clone(),
        Style::default()
            .fg(theme.accent)
            .add_modifier(Modifier::BOLD),
    )));
    lines.push(Line::from(""));

    // Checklist of stages.
    for (stage, status) in &a.steps {
        let (icon, color) = step_icon(theme, *status, app.ascii());
        let label_color = if *status == StepStatus::Pending {
            theme.dim
        } else {
            theme.fg
        };
        lines.push(Line::from(vec![
            Span::styled(format!("  {icon}  "), Style::default().fg(color)),
            Span::styled(stage.label().to_string(), Style::default().fg(label_color)),
        ]));
    }
    if let Some(rb) = a.rollback {
        let (icon, _) = step_icon(theme, rb, app.ascii());
        lines.push(Line::from(vec![
            Span::styled(format!("  {icon}  "), Style::default().fg(theme.warn)),
            Span::styled(
                "Roll back to previous container".to_string(),
                Style::default().fg(theme.warn),
            ),
        ]));
    }

    lines.push(Line::from(""));

    // Error detail, if any.
    if let Some(err) = &a.error {
        lines.push(Line::from(Span::styled(
            "ERROR".to_string(),
            Style::default().fg(theme.err).add_modifier(Modifier::BOLD),
        )));
        for l in err.lines() {
            lines.push(Line::from(Span::styled(
                format!("  {l}"),
                Style::default().fg(theme.err),
            )));
        }
        lines.push(Line::from(""));
    }

    // Recent output (tail of the detail log).
    if !a.log.is_empty() {
        lines.push(Line::from(Span::styled(
            "recent output".to_string(),
            Style::default().fg(theme.secondary),
        )));
        let start = a.log.len().saturating_sub(8);
        for l in &a.log[start..] {
            lines.push(Line::from(Span::styled(
                format!("  {l}"),
                Style::default().fg(theme.dim),
            )));
        }
        lines.push(Line::from(""));
    }

    let footer = if !a.finished {
        Span::styled(
            glyph(app, "working…   [ Cancel ]", "working...   [ Cancel ]").to_string(),
            Style::default().fg(theme.accent),
        )
    } else if a.success {
        Span::styled(
            glyph(
                app,
                "✔ update complete   [ Close ]",
                "[x] update complete   [ Close ]",
            )
            .to_string(),
            Style::default().fg(theme.ok),
        )
    } else {
        Span::styled(
            glyph(
                app,
                "✖ update failed — previous container restored   [ Close ]",
                "[!] update failed - previous container restored   [ Close ]",
            )
            .to_string(),
            Style::default().fg(theme.err),
        )
    };
    lines.push(Line::from(footer));

    let footer_y = area.y + 1 + lines.len().saturating_sub(1) as u16;

    f.render_widget(
        Paragraph::new(lines)
            .block(overlay_block(theme, " Applying update "))
            .wrap(Wrap { trim: false }),
        area,
    );
    push_region(
        regions,
        area.x + 1,
        footer_y,
        area.width.saturating_sub(2),
        ClickTarget::Action(UiAction::CancelOperation),
    );
}

fn draw_prune_progress(f: &mut Frame, app: &App, regions: &mut Vec<ClickRegion>) {
    let theme = app.theme();
    let Some(p) = app.prune() else {
        return;
    };
    let area = centered_rect(64, 50, f.area());
    f.render_widget(Clear, area);
    push_overlay_backdrop(regions, area);

    let mut lines: Vec<Line> = Vec::new();
    lines.push(Line::from(Span::styled(
        p.title.clone(),
        Style::default()
            .fg(theme.accent)
            .add_modifier(Modifier::BOLD),
    )));
    lines.push(Line::from(""));

    for step in &p.steps {
        let (icon, color) = step_icon(theme, step.status, app.ascii());
        let label_color = if step.status == StepStatus::Pending {
            theme.dim
        } else {
            theme.fg
        };
        let mut spans = vec![
            Span::styled(format!("  {icon}  "), Style::default().fg(color)),
            Span::styled(step.label.to_string(), Style::default().fg(label_color)),
        ];
        if !step.detail.is_empty() {
            let detail_color = if step.status == StepStatus::Failed {
                theme.err
            } else {
                theme.dim
            };
            spans.push(Span::styled(
                format!("  · {}", step.detail),
                Style::default().fg(detail_color),
            ));
        }
        lines.push(Line::from(spans));
    }

    lines.push(Line::from(""));

    // Overall progress bar.
    let done = p
        .steps
        .iter()
        .filter(|s| matches!(s.status, StepStatus::Done | StepStatus::Failed))
        .count();
    let total = p.steps.len().max(1);
    let bar_width = 30usize;
    let filled = bar_width * done / total;
    lines.push(Line::from(vec![
        Span::styled(
            format!(
                "  [{}{}]",
                glyph(app, "█", "#").repeat(filled),
                glyph(app, "░", "-").repeat(bar_width - filled)
            ),
            Style::default().fg(theme.accent),
        ),
        Span::styled(
            format!(" {done}/{total} · freed {}", format_bytes(p.total_freed)),
            Style::default().fg(theme.fg),
        ),
    ]));
    lines.push(Line::from(""));

    let footer = if !p.finished {
        Span::styled(
            glyph(app, "working…   [ Cancel ]", "working...   [ Cancel ]").to_string(),
            Style::default().fg(theme.accent),
        )
    } else if p.failures == 0 {
        Span::styled(
            ascii_text(
                &format!(
                    "✔ prune complete — freed {}   [ Close ]",
                    format_bytes(p.total_freed)
                ),
                app.ascii(),
            ),
            Style::default().fg(theme.ok),
        )
    } else {
        Span::styled(
            ascii_text(
                &format!(
                    "⚠ finished with {} error(s) — freed {}   [ Close ]",
                    p.failures,
                    format_bytes(p.total_freed)
                ),
                app.ascii(),
            ),
            Style::default().fg(theme.err),
        )
    };
    lines.push(Line::from(footer));

    let footer_y = area.y + 1 + lines.len().saturating_sub(1) as u16;

    f.render_widget(
        Paragraph::new(lines)
            .block(overlay_block(theme, " Pruning "))
            .wrap(Wrap { trim: false }),
        area,
    );
    push_region(
        regions,
        area.x + 1,
        footer_y,
        area.width.saturating_sub(2),
        ClickTarget::Action(UiAction::CancelOperation),
    );
}

/// Icon + color for an apply step status.
fn step_icon(
    theme: &crate::theme::Theme,
    status: StepStatus,
    ascii: bool,
) -> (&'static str, ratatui::style::Color) {
    match status {
        StepStatus::Pending => (if ascii { "[ ]" } else { "○" }, theme.dim),
        StepStatus::Running => (if ascii { "[~]" } else { "◐" }, theme.accent),
        StepStatus::Done => (if ascii { "[x]" } else { "✔" }, theme.ok),
        StepStatus::Failed => (if ascii { "[!]" } else { "✖" }, theme.err),
    }
}

fn glyph<'a>(app: &App, unicode: &'a str, ascii: &'a str) -> &'a str {
    if app.ascii() {
        ascii
    } else {
        unicode
    }
}

/// A centered rectangle occupying `percent_x` × `percent_y` of `r`, never smaller
/// than a readable floor (so overlays stay legible on tiny terminals).
fn centered_rect(percent_x: u16, percent_y: u16, r: Rect) -> Rect {
    let width = (r.width * percent_x / 100).max(MIN_OVERLAY_W.min(r.width));
    let height = (r.height * percent_y / 100).max(MIN_OVERLAY_H.min(r.height));
    centered(width, height, r)
}

/// A centered rectangle `percent_x` wide and exactly `height` rows tall (capped to
/// the available height), used for content-sized overlays like Help.
fn centered_rect_lines(percent_x: u16, height: u16, r: Rect) -> Rect {
    let width = (r.width * percent_x / 100).max(MIN_OVERLAY_W.min(r.width));
    let height = height.clamp(MIN_OVERLAY_H.min(r.height), r.height);
    centered(width, height, r)
}

/// Minimum overlay dimensions, so pop-ups don't clip to unreadable slivers.
const MIN_OVERLAY_W: u16 = 32;
const MIN_OVERLAY_H: u16 = 7;

/// Center a `width` × `height` rect within `r`.
fn centered(width: u16, height: u16, r: Rect) -> Rect {
    Rect {
        x: r.x + (r.width.saturating_sub(width)) / 2,
        y: r.y + (r.height.saturating_sub(height)) / 2,
        width,
        height,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn truncate_adds_ellipsis_only_when_needed() {
        assert_eq!(truncate_ellipsis("hello", 10, false), "hello");
        assert_eq!(truncate_ellipsis("hello", 5, false), "hello");
        assert_eq!(truncate_ellipsis("hello", 4, false), "hel…");
        assert_eq!(truncate_ellipsis("hello", 1, false), "…");
        assert_eq!(truncate_ellipsis("hello", 0, false), "");
        assert_eq!(truncate_ellipsis("界界", 3, false), "界…");
        assert_eq!(truncate_ellipsis("e\u{301}", 1, false), "e\u{301}");
        assert_eq!(truncate_ellipsis("hello", 4, true), "hel.");
    }

    #[test]
    fn compact_transition_trims_years_from_dates() {
        assert_eq!(
            compact_transition("2026-04-16 → 2026-07-28"),
            "04-16 → 07-28"
        );
        // Non-date tokens are left untouched.
        assert_eq!(compact_transition("1.0 → 1.1"), "1.0 → 1.1");
    }
}
