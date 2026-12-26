use crate::{
    app::{App, Mode},
    model::{project_from_title, title_body, Column, Rgb},
};
use ratatui::{
    layout::{Alignment, Constraint, Direction, Layout, Position, Rect},
    style::{Color, Modifier, Style, Stylize},
    text::{Line, Span},
    widgets::{Block, BorderType, Borders, Clear, Padding, Paragraph},
    Frame,
};
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

// ── palette: bone, soot, oxidised metal ────────────────────────────────────────
const BG: Color = Color::Rgb(0, 0, 0);
const SOOT: Color = Color::Rgb(13, 13, 12);
const SOOT_HI: Color = Color::Rgb(30, 29, 26);
const SLATE: Color = Color::Rgb(52, 51, 47);
const ASH: Color = Color::Rgb(108, 104, 94);
const BONE_DIM: Color = Color::Rgb(160, 153, 136);
const BONE: Color = Color::Rgb(222, 214, 192);
const ICHOR: Color = Color::Rgb(152, 190, 112);
const OXIDE: Color = Color::Rgb(96, 156, 146);
const RUST: Color = Color::Rgb(214, 150, 78);
const BLOOD: Color = Color::Rgb(200, 78, 66);

fn column_color(column: Column) -> Color {
    match column {
        Column::Todo => BONE,
        Column::Going => ICHOR,
        Column::Done => OXIDE,
    }
}

fn column_glyph(column: Column) -> &'static str {
    match column {
        Column::Todo => "░",
        Column::Going => "▒",
        Column::Done => "▓",
    }
}

fn rgb(color: Rgb) -> Color {
    Color::Rgb(color[0], color[1], color[2])
}

fn dim(color: Rgb, factor: f32) -> Color {
    let scale = |channel: u8| (channel as f32 * factor) as u8;
    Color::Rgb(scale(color[0]), scale(color[1]), scale(color[2]))
}

pub fn draw(frame: &mut Frame<'_>, app: &App) {
    let area = frame.area();
    frame.render_widget(Block::default().style(Style::default().bg(BG)), area);

    let title = pick_title(area);
    let banner_height = title.map(|t| t.len() as u16 + 3).unwrap_or(1);
    let regions = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(banner_height),
            Constraint::Length(1),
            Constraint::Min(5),
            Constraint::Length(1),
        ])
        .split(area);

    match title {
        Some(title) => frame.render_widget(
            Paragraph::new(banner(area.width as usize, title, app.tick)),
            regions[0],
        ),
        None => frame.render_widget(
            Paragraph::new(Line::from(vec![
                Span::styled("░▒▓ ", Style::default().fg(SLATE)),
                Span::styled("𝕶𝕬𝕹𝕿𝖀𝕴", Style::default().fg(BONE).bold()),
                Span::styled(" ▓▒░", Style::default().fg(SLATE)),
            ]))
            .alignment(Alignment::Center),
            regions[0],
        ),
    }

    render_status(frame, app, regions[1]);
    render_board(frame, app, regions[2]);
    render_footer(frame, app, regions[3]);

    match &app.mode {
        Mode::Input {
            task_id,
            input,
            cursor,
        } => render_input(frame, app, area, task_id.is_some(), input, *cursor),
        Mode::ConfirmDelete(task_id) => render_confirm(frame, app, area, *task_id),
        _ => {}
    }
}

// ── banner ─────────────────────────────────────────────────────────────────────

// Pirata One (a readable blackletter), rasterised into quadrant blocks.
const TITLE_LARGE: &[&str] = &[
    " ▗▄▖    ▄▖         ▄▄        ▄▖  ▄▄     ▗▄▄▄▄▄▄▄█▌     ▄▄    ▗▄       ▗▄",
    " ▜██ ▗▟██      ▄▟█████▖     ███████▙    ▜████████▀    ▜██▌ ▟██▘    ▗▟██▘",
    " ▐██  ███      ██▌ ▝██▌     ▐██  ▜██        ██▌        ██▌ ▐██      ▐██",
    " ▐██  ▐██      ██▌  ██▌     ▐██  ▐██        ██▌        ██▌ ▐██      ▐██",
    " ▐██  ▟█▛      ██▌  ██▌     ▐██  ▐██        ██▌        ██▌ ▐██      ▐██",
    " ▐████▛        ██▙▄▄██▙     ▐██  ▐██        ██▌        ██▌ ▐██      ▐██",
    " ▐█████        ██▛ ▝██▌     ▐██  ▐██        ██▌        ██▌ ▐██      ▐██",
    " ▐██▝██▙       ██▌  ██▌     ▐██  ▐██        ██▌        ██▌ ▐██      ▐██",
    " ▐██ ▜██▖      ██▌  ██▌     ▐██  ▐██        ██▌        ██▙ ▐██      ▐██",
    " ▐██▙ ▜██▙     ███▖ ███     ▐██▙ ▐██▖      ▗██▙        ▜██████▙     ▟█▛▀",
    "▗▛▀▘   ▀▘     ▟▀▀   ▝▀     ▗▟▛▀▘ ▝▀▀       █▀▘          ▀▀  ▀▀     ▝▀",
];
const TITLE_SMALL: &[&str] = &[
    "▗▄▖  ▗▄        ▄▄▖      ▗▄ ▗▄▖     ▗▄▄▄▄▄▄▖     ▄▄   ▄▄",
    "▜█▌▝██▘     ▗█▛▀██     ▝▜█▛▜██     ▜▛▀██▀▀▀    ▝▜█▌▐██     ▗▟█▌",
    "▐█▌ ██      ▐█▌ ██      ▐█▌ ██        ██        ▐█▌ ██      ▐█▌",
    "▐█▌ ██      ▐█▌ ██      ▐█▌ ██        ██        ▐█▌ ██      ▐█▌",
    "▐███▛       ▐█▙▄██▄     ▐█▌ ██        ██        ▐█▌ ██      ▐█▌",
    "▐███▙       ▐█▌ ██      ▐█▌ ██        ██        ▐█▌ ██      ▐█▌",
    "▐█▛▜█▙      ▐█▌ ██      ▐█▌ ██        ██        ▐█▌ ██      ▐█▌",
    "▐██ ██▙     ▐█▙ ██▄     ▐█▙ ██▄       ██▖       ▐██▄██▖     ▟█▙",
    "▛▀  ▝▀▘     ▛▀  ▝▀      ▛▀  ▝▀       ▐▀▘         ▀▀ ▀▀     ▝▀▘",
];

const TITLE_PAD: usize = 2;

fn title_width(title: &[&str]) -> usize {
    title.iter().map(|row| row.width()).max().unwrap_or(0)
}

fn pod_width(title: &[&str]) -> usize {
    title_width(title) + TITLE_PAD * 2 + 2
}

/// The largest title that fits, or `None` when only a one-line title fits.
fn pick_title(area: Rect) -> Option<&'static [&'static str]> {
    [(TITLE_LARGE, 20), (TITLE_SMALL, 0)]
        .into_iter()
        .find(|(title, margin)| {
            area.width as usize >= pod_width(title) + margin
                && area.height as usize >= title.len() + 22
        })
        .map(|(title, _)| title)
}

fn cap_row(row: usize, rows: usize) -> &'static str {
    match row {
        r if r == 0 || r == rows - 1 => " ░▒▓█═",
        r if r == 1 || r == rows - 2 => "((◉))─",
        2 => "  ┃ ╭─",
        r if r == rows - 3 => "  ┃ ╰─",
        _ => "  ┃ │ ",
    }
}

fn spine_row(row: usize, rows: usize) -> &'static str {
    match row {
        0 => "═╤═══╤══",
        r if r == rows - 1 => "═╧═══╧══",
        r if r == 1 || r == rows - 2 => "╢▓╟─╢▓╟─",
        r if r % 2 == 0 => "╲│╱ ╲│╱ ",
        _ => "╱│╲ ╱│╲ ",
    }
}

fn cord(row: usize, rows: usize) -> char {
    if row == 0 || row == rows - 1 {
        '═'
    } else if row == 1 || row == rows - 2 {
        '─'
    } else {
        ' '
    }
}

fn lerp(from: Color, to: Color, t: f32) -> Color {
    match (from, to) {
        (Color::Rgb(r1, g1, b1), Color::Rgb(r2, g2, b2)) => {
            let mix = |a: u8, b: u8| (a as f32 + (b as f32 - a as f32) * t) as u8;
            Color::Rgb(mix(r1, r2), mix(g1, g2), mix(b1, b2))
        }
        _ => from,
    }
}

fn banner(width: usize, title: &[&str], tick: u64) -> Vec<Line<'static>> {
    let rows = title.len() + 2;
    let inner_width = title_width(title) + TITLE_PAD * 2;
    let pad = " ".repeat(TITLE_PAD);
    let mut center: Vec<String> = Vec::with_capacity(rows);
    center.push(format!("╦{}╦", "═".repeat(inner_width)));
    for glyph in title {
        let fill = " ".repeat(title_width(title) - glyph.width());
        center.push(format!("║{pad}{glyph}{fill}{pad}║"));
    }
    let subtitle = "╡ biomechanical task ledger ╞";
    let fill = inner_width.saturating_sub(subtitle.width());
    center.push(format!(
        "╩{}{}{}╩",
        "═".repeat(fill / 2),
        subtitle,
        "═".repeat(fill - fill / 2)
    ));

    let center_width = pod_width(title);
    let side = width.saturating_sub(center_width) / 2;
    let right_side = width.saturating_sub(center_width) - side;
    let cap_width = cap_row(0, rows).chars().count();

    let title_rows = title.len();
    let center_x = width as f32 / 2.0;
    (0..rows)
        .map(|row| {
            let left = if side >= cap_width + 4 {
                let spine_width = side - cap_width;
                let period: Vec<char> = spine_row(row, rows).chars().collect();
                let whole = spine_width / period.len() * period.len();
                let spine: String = std::iter::repeat_n(cord(row, rows), spine_width - whole)
                    .chain(period.iter().copied().cycle().take(whole))
                    .collect();
                format!("{}{}", cap_row(row, rows), spine)
            } else {
                " ".repeat(side)
            };
            let mut right = mirror(&left);
            if right_side > side {
                let has_spine = side >= cap_width + 4;
                right.insert(0, if has_spine { cord(row, rows) } else { ' ' });
            }

            let mut cells: Vec<(char, Color)> = Vec::with_capacity(width);
            let mut x = 0usize;
            let push_ornament = |text: &str, cells: &mut Vec<(char, Color)>, x: &mut usize| {
                for ch in text.chars() {
                    let distance = (*x as f32 + 0.5 - center_x).abs();
                    cells.push((ch, living_color(ch, row, rows, distance, tick)));
                    *x += 1;
                }
            };
            push_ornament(&left, &mut cells, &mut x);
            if row == 0 || row == rows - 1 {
                push_ornament(&center[row], &mut cells, &mut x);
            } else {
                let chars: Vec<char> = center[row].chars().collect();
                let t = (row - 1) as f32 / (title_rows.max(2) - 1) as f32;
                let shade = lerp(BONE, ASH, t * t);
                let last = chars.len() - 1;
                for (column, ch) in chars.into_iter().enumerate() {
                    let color = if column == 0 || column == last {
                        ASH
                    } else {
                        glint(shade, column, row - 1, tick)
                    };
                    cells.push((ch, color));
                    x += 1;
                }
            }
            push_ornament(&right, &mut cells, &mut x);
            Line::from(group_cells(cells, Modifier::BOLD))
        })
        .collect()
}

/// A diagonal highlight that sweeps across the title every few seconds.
fn glint(base: Color, column: usize, row: usize, tick: u64) -> Color {
    const PERIOD: u64 = 110;
    let position = (tick % PERIOD) as f32 * 1.6 - 20.0;
    let offset = column as f32 - row as f32 * 0.9 - position;
    let strength = (1.0 - offset.abs() / 3.5).max(0.0);
    lerp(base, Color::Rgb(255, 250, 236), strength)
}

/// Colours for the biomechanical spine: vertebrae pulse, ichor drips through the
/// hoses towards the title, and the valves beat like a heart.
fn living_color(ch: char, row: usize, rows: usize, distance: f32, tick: u64) -> Color {
    let t = tick as f32;
    match ch {
        '◉' => {
            let beat = tick % 140;
            if beat < 3 || (7..10).contains(&beat) {
                Color::Rgb(196, 236, 150)
            } else {
                Color::Rgb(78, 104, 56)
            }
        }
        '▓' => {
            let wave = ((distance * 0.32 + t * 0.025).sin() + 1.0) / 2.0;
            lerp(Color::Rgb(84, 81, 72), ICHOR, wave.powi(4))
        }
        '─' if row == 1 || row == rows - 2 => {
            if (distance as u64 + tick / 12).is_multiple_of(13) {
                ICHOR
            } else {
                SLATE
            }
        }
        _ => ornament_color(ch),
    }
}

fn group_cells(cells: Vec<(char, Color)>, modifier: Modifier) -> Vec<Span<'static>> {
    let mut spans = Vec::new();
    let mut current = String::new();
    let mut current_color: Option<Color> = None;
    for (ch, color) in cells {
        if current_color != Some(color) && !current.is_empty() {
            spans.push(Span::styled(
                std::mem::take(&mut current),
                Style::default()
                    .fg(current_color.unwrap_or(SLATE))
                    .add_modifier(modifier),
            ));
        }
        current_color = Some(color);
        current.push(ch);
    }
    if !current.is_empty() {
        spans.push(Span::styled(
            current,
            Style::default()
                .fg(current_color.unwrap_or(SLATE))
                .add_modifier(modifier),
        ));
    }
    spans
}

fn mirror(text: &str) -> String {
    text.chars()
        .rev()
        .map(|ch| match ch {
            '╲' => '╱',
            '╱' => '╲',
            '(' => ')',
            ')' => '(',
            '╢' => '╟',
            '╟' => '╢',
            '╭' => '╮',
            '╮' => '╭',
            '╰' => '╯',
            '╯' => '╰',
            '╔' => '╗',
            '╗' => '╔',
            '╚' => '╝',
            '╝' => '╚',
            '╡' => '╞',
            '╞' => '╡',
            other => other,
        })
        .collect()
}

fn ornament_color(ch: char) -> Color {
    match ch {
        '◉' => ICHOR,
        '▓' => BONE_DIM,
        '█' => ASH,
        '▒' => Color::Rgb(78, 76, 69),
        '░' => SLATE,
        '(' | ')' => ASH,
        'a'..='z' => ASH,
        '╲' | '╱' | '│' => Color::Rgb(72, 70, 64),
        _ => SLATE,
    }
}

fn ornament_spans(text: &str) -> Vec<Span<'static>> {
    let mut spans = Vec::new();
    let mut current = String::new();
    let mut current_color = None;
    for ch in text.chars() {
        let color = ornament_color(ch);
        if current_color != Some(color) && !current.is_empty() {
            spans.push(Span::styled(
                std::mem::take(&mut current),
                Style::default().fg(current_color.unwrap_or(SLATE)),
            ));
        }
        current_color = Some(color);
        current.push(ch);
    }
    if !current.is_empty() {
        spans.push(Span::styled(
            current,
            Style::default().fg(current_color.unwrap_or(SLATE)),
        ));
    }
    spans
}

// ── status line: project legend + notice ──────────────────────────────────────

fn render_status(frame: &mut Frame<'_>, app: &App, area: Rect) {
    let projects = app.board.projects();
    let mut spans = vec![Span::raw(" ")];
    if projects.is_empty() {
        spans.push(Span::styled(
            "no projects yet · start a task with [NAME] to tag it",
            Style::default().fg(ASH),
        ));
    } else {
        for (name, count) in &projects {
            let color = app.board.project_color(name).map(rgb).unwrap_or(BONE_DIM);
            spans.push(Span::styled("◆ ", Style::default().fg(color)));
            spans.push(Span::styled(
                name.clone(),
                Style::default().fg(color).bold(),
            ));
            spans.push(Span::styled(
                format!(" {count}   "),
                Style::default().fg(ASH),
            ));
        }
    }
    frame.render_widget(Paragraph::new(Line::from(spans)), area);

    if let Some(notice) = &app.notice {
        frame.render_widget(
            Paragraph::new(Line::from(vec![
                Span::styled(notice.clone(), Style::default().fg(RUST)),
                Span::raw(" "),
            ]))
            .alignment(Alignment::Right),
            area,
        );
    }
}

// ── board ──────────────────────────────────────────────────────────────────────

fn render_board(frame: &mut Frame<'_>, app: &App, area: Rect) {
    let columns = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([
            Constraint::Fill(1),
            Constraint::Length(1),
            Constraint::Fill(1),
            Constraint::Length(1),
            Constraint::Fill(1),
        ])
        .split(area);
    for index in 0..3 {
        render_column(frame, app, index, columns[index * 2]);
    }
}

struct Card {
    id: u64,
    project: Option<(String, Option<Rgb>)>,
    lines: Vec<String>,
    done: bool,
}

impl Card {
    fn height(&self) -> u16 {
        2 + self.lines.len() as u16 + u16::from(self.project.is_some())
    }
}

fn render_column(frame: &mut Frame<'_>, app: &App, index: usize, area: Rect) {
    let column = Column::from_index(index);
    let active = app.column == index;
    let accent = column_color(column);
    let tasks: Vec<_> = app.column_tasks(index).collect();

    let title_style = if active {
        Style::default().fg(accent).add_modifier(Modifier::BOLD)
    } else {
        Style::default().fg(ASH)
    };
    let mut block = Block::default()
        .borders(Borders::ALL)
        .border_type(if active {
            BorderType::Thick
        } else {
            BorderType::Plain
        })
        .border_style(Style::default().fg(if active { accent } else { SLATE }))
        .title(Line::from(vec![
            Span::styled(format!(" {} ", column_glyph(column)), title_style),
            Span::styled(format!("{} ", column.title()), title_style),
        ]))
        .title(
            Line::from(Span::styled(format!(" {:02} ", tasks.len()), title_style)).right_aligned(),
        )
        .padding(Padding::horizontal(1))
        .style(Style::default().bg(BG));

    let inner_probe = block.clone().inner(area);
    let text_width = inner_probe.width.saturating_sub(4) as usize;
    let cards: Vec<Card> = tasks
        .iter()
        .map(|task| {
            let project = project_from_title(&task.title).map(|name| {
                let color = app.board.project_color(&name);
                (name, color)
            });
            Card {
                id: task.id,
                project,
                lines: wrap(title_body(&task.title), text_width.max(1), 3),
                done: column == Column::Done,
            }
        })
        .collect();

    let selected = app.rows[index].min(cards.len().saturating_sub(1));
    let available = inner_probe.height;
    let mut start = selected;
    let mut used = cards.get(selected).map(Card::height).unwrap_or(0);
    while start > 0 && used + cards[start - 1].height() <= available {
        start -= 1;
        used += cards[start].height();
    }
    let mut end = start;
    let mut height = 0;
    while end < cards.len() && height + cards[end].height() <= available {
        height += cards[end].height();
        end += 1;
    }

    let mut overflow = Vec::new();
    if start > 0 {
        overflow.push(format!("▲ {start}"));
    }
    if end < cards.len() {
        overflow.push(format!("▼ {}", cards.len() - end));
    }
    if !overflow.is_empty() {
        block = block.title_bottom(
            Line::from(Span::styled(
                format!(" {} more ", overflow.join("  ")),
                Style::default().fg(if active { accent } else { ASH }),
            ))
            .right_aligned(),
        );
    }

    let inner = block.inner(area);
    frame.render_widget(block, area);

    if cards.is_empty() {
        render_empty_column(frame, inner, active, app.tick);
        return;
    }

    let carried = app.carried_task_id();
    let mut y = inner.y;
    for (row, card) in cards.iter().enumerate().take(end).skip(start) {
        let card_area = Rect::new(inner.x, y, inner.width, card.height());
        y += card.height();
        let is_carried = carried == Some(card.id);
        let is_selected = active && row == selected;
        render_card(
            frame,
            card,
            card_area,
            is_selected,
            is_carried,
            accent,
            app.tick,
        );
    }
}

fn render_card(
    frame: &mut Frame<'_>,
    card: &Card,
    area: Rect,
    selected: bool,
    carried: bool,
    accent: Color,
    tick: u64,
) {
    let breath = ((tick as f32 * 0.025).sin() + 1.0) / 2.0;
    let project_color = card.project.as_ref().and_then(|(_, color)| *color);
    let (border_type, border_color, background) = if carried {
        let flicker = ((tick as f32 * 0.08).sin() + 1.0) / 2.0;
        (
            BorderType::Double,
            lerp(RUST, Color::Rgb(255, 196, 120), flicker * 0.6),
            SOOT_HI,
        )
    } else if selected {
        (
            BorderType::Thick,
            lerp(accent, Color::Rgb(40, 40, 36), breath * 0.55),
            SOOT_HI,
        )
    } else {
        (
            BorderType::Rounded,
            project_color.map(|c| dim(c, 0.42)).unwrap_or(SLATE),
            SOOT,
        )
    };
    let mut block = Block::default()
        .borders(Borders::ALL)
        .border_type(border_type)
        .border_style(Style::default().fg(border_color))
        .padding(Padding::horizontal(1))
        .style(Style::default().bg(background));
    if carried {
        block = block.title(
            Line::from(Span::styled(
                " ✥ moving ",
                Style::default().fg(RUST).add_modifier(Modifier::BOLD),
            ))
            .right_aligned(),
        );
    } else if selected {
        block = block.title(Span::styled("▶", Style::default().fg(accent)));
    }

    let text_color = if selected || carried {
        BONE
    } else if card.done {
        ASH
    } else {
        BONE_DIM
    };
    let mut lines = Vec::new();
    if let Some((name, color)) = &card.project {
        let color = color.map(rgb).unwrap_or(BONE_DIM);
        lines.push(Line::from(vec![
            Span::styled("◆ ", Style::default().fg(color)),
            Span::styled(name.clone(), Style::default().fg(color).bold()),
        ]));
    }
    for (index, line) in card.lines.iter().enumerate() {
        let mut spans = Vec::new();
        if card.done && index == 0 {
            spans.push(Span::styled("✓ ", Style::default().fg(OXIDE)));
        }
        let mut style = Style::default().fg(text_color);
        if selected || carried {
            style = style.add_modifier(Modifier::BOLD);
        }
        spans.push(Span::styled(line.clone(), style));
        lines.push(Line::from(spans));
    }
    frame.render_widget(Paragraph::new(lines).block(block), area);
}

const EMPTY_ART: [&str; 3] = [" ╓─╥─╥─╥─╖ ", "═╣ ░▒▓▒░ ╠═", " ╙─╨─╨─╨─╜ "];

fn render_empty_column(frame: &mut Frame<'_>, area: Rect, active: bool, tick: u64) {
    let mut lines: Vec<Line<'_>> = Vec::new();
    let top_pad = area.height.saturating_sub(6) / 2;
    for _ in 0..top_pad {
        lines.push(Line::from(""));
    }
    const FLOW: [char; 4] = ['░', '▒', '▓', '▒'];
    for row in EMPTY_ART {
        let mut shade = 0;
        let animated: String = row
            .chars()
            .map(|ch| {
                if matches!(ch, '░' | '▒' | '▓') {
                    shade += 1;
                    FLOW[(shade + (tick / 25) as usize) % FLOW.len()]
                } else {
                    ch
                }
            })
            .collect();
        lines.push(Line::from(ornament_spans(&animated)));
    }
    lines.push(Line::from(""));
    lines.push(Line::from(Span::styled("empty", Style::default().fg(ASH))));
    if active {
        lines.push(Line::from(vec![
            keycap("⏎"),
            Span::styled(" new task", Style::default().fg(BONE_DIM)),
        ]));
    }
    frame.render_widget(Paragraph::new(lines).alignment(Alignment::Center), area);
}

// ── footer ─────────────────────────────────────────────────────────────────────

fn keycap(label: &str) -> Span<'static> {
    Span::styled(
        format!(" {label} "),
        Style::default()
            .fg(BG)
            .bg(BONE_DIM)
            .add_modifier(Modifier::BOLD),
    )
}

fn render_footer(frame: &mut Frame<'_>, app: &App, area: Rect) {
    let hints: &[(&str, &str)] = match app.mode {
        Mode::Normal => &[
            ("⏎", "new"),
            ("⇥", "edit"),
            ("space", "move"),
            ("⌫", "delete"),
            ("←↑↓→", "select"),
            ("esc", "quit"),
        ],
        Mode::Carry { .. } => &[
            ("←→", "carry to column"),
            ("↑↓", "reorder"),
            ("space/⏎", "drop"),
            ("esc", "cancel"),
        ],
        Mode::Input { .. } => &[
            ("⏎", "save"),
            ("esc", "cancel"),
            ("[NAME] title", "tags a project"),
        ],
        Mode::ConfirmDelete(_) => &[("⏎", "delete"), ("esc", "keep")],
    };
    let mut spans = vec![Span::raw(" ")];
    for (key, label) in hints {
        spans.push(keycap(key));
        spans.push(Span::styled(
            format!(" {label}   "),
            Style::default().fg(ASH),
        ));
    }
    if matches!(app.mode, Mode::Normal) && area.width > 110 {
        spans.push(Span::styled(
            "shift+arrows moves instantly",
            Style::default().fg(SLATE),
        ));
    }
    frame.render_widget(Paragraph::new(Line::from(spans)), area);
}

// ── dialogs ────────────────────────────────────────────────────────────────────

fn dialog(
    frame: &mut Frame<'_>,
    area: Rect,
    width: u16,
    height: u16,
    title: Line<'static>,
    color: Color,
) -> Rect {
    let width = width
        .min(area.width.saturating_sub(2))
        .max(20)
        .min(area.width);
    let height = height.min(area.height);
    let rect = Rect::new(
        area.x + (area.width.saturating_sub(width)) / 2,
        area.y + (area.height.saturating_sub(height)) / 2,
        width,
        height,
    );
    frame.render_widget(Clear, rect);
    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Double)
        .border_style(Style::default().fg(color))
        .title(title)
        .padding(Padding::new(2, 2, 1, 0))
        .style(Style::default().bg(SOOT));
    let inner = block.inner(rect);
    frame.render_widget(block, rect);
    inner
}

fn render_input(
    frame: &mut Frame<'_>,
    app: &App,
    area: Rect,
    editing: bool,
    input: &str,
    cursor: usize,
) {
    let column = Column::from_index(app.column);
    let accent = column_color(column);
    let title = if editing {
        Line::from(Span::styled(
            " ✎ EDIT TASK ",
            Style::default().fg(accent).add_modifier(Modifier::BOLD),
        ))
    } else {
        Line::from(vec![
            Span::styled(
                " ✚ NEW TASK ",
                Style::default().fg(accent).add_modifier(Modifier::BOLD),
            ),
            Span::styled(format!("→ {} ", column.title()), Style::default().fg(ASH)),
        ])
    };
    let inner = dialog(frame, area, 72, 8, title, accent);

    let project = app.input_project();
    let tag_color = project
        .as_ref()
        .map(|(_, color)| color.map(rgb).unwrap_or(BONE));
    let tag_len = if project.is_some() {
        input
            .find(']')
            .map(|end| input[..=end].chars().count())
            .unwrap_or(0)
    } else {
        0
    };

    // Horizontal scrolling so the cursor is always visible.
    let prompt = "▸ ";
    let field_width = inner.width.saturating_sub(prompt.width() as u16 + 1) as usize;
    let chars: Vec<char> = input.chars().collect();
    let mut start = 0;
    while chars[start..cursor]
        .iter()
        .map(|c| c.width().unwrap_or(0))
        .sum::<usize>()
        > field_width
    {
        start += 1;
    }
    let mut spans = vec![Span::styled(prompt, Style::default().fg(accent))];
    let mut cursor_x = inner.x + prompt.width() as u16;
    let mut used = 0;
    for (index, ch) in chars.iter().enumerate().skip(start) {
        let ch_width = ch.width().unwrap_or(0);
        if used + ch_width > field_width {
            break;
        }
        let style = match tag_color {
            Some(color) if index < tag_len => Style::default().fg(color).bold(),
            _ => Style::default().fg(BONE),
        };
        spans.push(Span::styled(ch.to_string(), style));
        if index < cursor {
            cursor_x += ch_width as u16;
        }
        used += ch_width;
    }

    let detail = match &project {
        Some((name, Some(color))) => Line::from(vec![
            Span::styled("project  ", Style::default().fg(ASH)),
            Span::styled(format!("◆ {name}"), Style::default().fg(rgb(*color)).bold()),
        ]),
        Some((name, None)) => Line::from(vec![
            Span::styled("project  ", Style::default().fg(ASH)),
            Span::styled(format!("◆ {name}"), Style::default().fg(BONE).bold()),
            Span::styled("  new · gets its own colour", Style::default().fg(ASH)),
        ]),
        None => Line::from(Span::styled(
            "tip  start with [NAME] to tag a project, e.g. [API] fix login",
            Style::default().fg(ASH),
        )),
    };
    let rule = Line::from(Span::styled(
        "─".repeat(inner.width as usize),
        Style::default().fg(SLATE),
    ));
    frame.render_widget(
        Paragraph::new(vec![Line::from(spans), rule, Line::from(""), detail]),
        inner,
    );
    frame.set_cursor_position(Position::new(cursor_x, inner.y));
}

fn render_confirm(frame: &mut Frame<'_>, app: &App, area: Rect, task_id: u64) {
    let title = app
        .board
        .tasks
        .iter()
        .find(|task| task.id == task_id)
        .map(|task| task.title.clone())
        .unwrap_or_default();
    let inner = dialog(
        frame,
        area,
        56,
        8,
        Line::from(Span::styled(
            " ✖ DELETE TASK ",
            Style::default().fg(BLOOD).add_modifier(Modifier::BOLD),
        )),
        BLOOD,
    );
    let body = wrap(&title, inner.width as usize, 2);
    let mut lines: Vec<Line<'_>> = body
        .into_iter()
        .map(|line| Line::from(Span::styled(line, Style::default().fg(BONE))))
        .collect();
    lines.push(Line::from(""));
    lines.push(Line::from(vec![
        Span::styled(" ⏎ ", Style::default().fg(BG).bg(BLOOD).bold()),
        Span::styled(" delete     ", Style::default().fg(ASH)),
        keycap("esc"),
        Span::styled(" keep", Style::default().fg(ASH)),
    ]));
    frame.render_widget(Paragraph::new(lines).alignment(Alignment::Center), inner);
}

// ── text helpers ───────────────────────────────────────────────────────────────

/// Word-wraps `text` to `width` columns, at most `max_lines`, ending in `…` if cut.
fn wrap(text: &str, width: usize, max_lines: usize) -> Vec<String> {
    let width = width.max(1);
    let mut lines: Vec<String> = Vec::new();
    let mut current = String::new();
    for word in text.split_whitespace() {
        let needed = if current.is_empty() {
            word.width()
        } else {
            current.width() + 1 + word.width()
        };
        if needed <= width {
            if !current.is_empty() {
                current.push(' ');
            }
            current.push_str(word);
            continue;
        }
        if !current.is_empty() {
            lines.push(std::mem::take(&mut current));
        }
        for ch in word.chars() {
            if current.width() + ch.width().unwrap_or(0) > width {
                lines.push(std::mem::take(&mut current));
            }
            current.push(ch);
        }
    }
    if !current.is_empty() || lines.is_empty() {
        lines.push(current);
    }
    if lines.len() > max_lines {
        lines.truncate(max_lines);
        let last = lines.last_mut().expect("max_lines > 0");
        while last.width() + 1 > width && last.pop().is_some() {}
        last.push('…');
    }
    lines
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Board, Task};
    use ratatui::{backend::TestBackend, Terminal};

    fn render(app: &App, width: u16, height: u16) -> String {
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        terminal.draw(|frame| draw(frame, app)).unwrap();
        let buffer = terminal.backend().buffer().clone();
        let mut out = String::new();
        for y in 0..height {
            for x in 0..width {
                out.push_str(buffer[(x, y)].symbol());
            }
            out.push('\n');
        }
        out
    }

    fn sample() -> App {
        let mut board = Board::default();
        let titles = [
            (
                "[API] wire up auth flow for the mobile clients",
                Column::Todo,
            ),
            ("[WEB] landing page hero", Column::Todo),
            ("buy coffee", Column::Todo),
            ("[API] rate limiter", Column::Going),
            ("[OPS] rotate certs", Column::Done),
        ];
        for (id, (title, column)) in titles.iter().enumerate() {
            board.tasks.push(Task {
                id: id as u64 + 1,
                title: title.to_string(),
                column: *column,
                ..Task::default()
            });
        }
        board.sync_projects();
        App::new(
            board,
            std::env::temp_dir().join("kantui-ui-test/board.json"),
        )
    }

    #[test]
    fn banner_animates() {
        let mut app = sample();
        let frame = |app: &App| {
            let mut terminal = Terminal::new(TestBackend::new(140, 40)).unwrap();
            terminal.draw(|frame| draw(frame, app)).unwrap();
            terminal.backend().buffer().clone()
        };
        app.tick = 0;
        let first = frame(&app);
        app.tick = 40;
        let later = frame(&app);
        assert_ne!(
            first, later,
            "frames should differ as the animation advances"
        );
    }

    #[test]
    fn wraps_and_truncates() {
        assert_eq!(wrap("a bb ccc", 4, 3), vec!["a bb", "ccc"]);
        assert_eq!(wrap("aaaa bbbb cccc dddd", 4, 2), vec!["aaaa", "bbb…"]);
        assert_eq!(wrap("", 4, 2), vec![""]);
    }

    #[test]
    fn renders_at_many_sizes() {
        let app = sample();
        for (w, h) in [(20, 8), (60, 20), (100, 32), (140, 40)] {
            let _ = render(&app, w, h);
        }
        let empty = App::new(Board::default(), std::env::temp_dir().join("x/board.json"));
        let _ = render(&empty, 120, 36);
        if std::env::var("KANTUI_SNAPSHOT").is_ok() {
            println!("{}", render(&app, 120, 34));
            println!("{}", render(&empty, 90, 30));
            println!("{}", render(&app, 64, 20));
            let mut carry = sample();
            carry.handle_key(crossterm::event::KeyEvent::from(
                crossterm::event::KeyCode::Char(' '),
            ));
            carry.handle_key(crossterm::event::KeyEvent::from(
                crossterm::event::KeyCode::Right,
            ));
            println!("{}", render(&carry, 100, 28));
            let mut input = sample();
            input.handle_key(crossterm::event::KeyEvent::from(
                crossterm::event::KeyCode::Enter,
            ));
            for ch in "[web] fix footer".chars() {
                input.handle_key(crossterm::event::KeyEvent::from(
                    crossterm::event::KeyCode::Char(ch),
                ));
            }
            println!("{}", render(&input, 100, 28));
        }
    }
}
