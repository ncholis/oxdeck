//! Draws a built-in terminal and translates keyboard and mouse input for it.
use crate::style::*;
use eframe::egui::{
    self, Color32, CursorIcon, Event, EventFilter, FontId, Id, Key, Modifiers, Painter, Pos2, Rect,
    Response, Sense, Stroke, Ui, ViewportCommand, pos2,
    text::{LayoutJob, TextFormat},
    vec2,
};
use oxdeck_pal::terminal::{BACKGROUND, Cell, Cursor, Mode, Terminal};

const PADDING: f32 = 6.;
const SELECTION: Color32 = Color32::from_rgb(98, 44, 20);

fn rgb([r, g, b]: [u8; 3]) -> Color32 {
    Color32::from_rgb(r, g, b)
}

/// Show the terminal in `rect`. It takes the keyboard while `active`.
pub fn show(ui: &mut Ui, terminal: &Terminal, rect: Rect, id: Id, active: bool) -> Response {
    let ctx = ui.ctx().clone();
    terminal.on_change({
        let ctx = ctx.clone();
        move || ctx.request_repaint()
    });
    let font = FontId::monospace(13.);
    let scale = ctx.pixels_per_point();
    // Laid-out text rounds advances to pixels, which the nominal glyph width does not.
    let (width, height) = ctx.fonts(|f| {
        let sample = f.layout_no_wrap("M".repeat(20), font.clone(), INK);
        (sample.size().x / 20., f.row_height(&font))
    });
    let cell = vec2(width, (height * scale).round() / scale);
    let inner = rect.shrink(PADDING);
    let columns = (inner.width() / cell.x).floor().clamp(2., 1000.) as u16;
    let lines = (inner.height() / cell.y).floor().clamp(1., 1000.) as u16;
    let pixels = cell * scale;
    terminal.resize(columns, lines, [pixels.x as u16, pixels.y as u16]);

    let response = ui
        .interact(rect, id, Sense::click_and_drag())
        .on_hover_cursor(CursorIcon::Text);
    let mode = terminal.mode();
    if active {
        response.request_focus();
        ctx.memory_mut(|m| {
            m.set_focus_lock_filter(
                id,
                EventFilter {
                    tab: true,
                    horizontal_arrows: true,
                    vertical_arrows: true,
                    escape: true,
                },
            );
        });
        keyboard(ui, terminal, mode);
    }
    let at = |pos: Pos2| {
        let offset = (pos - inner.min) / cell;
        let column = offset.x.clamp(0., f32::from(columns) - 0.01);
        let line = offset.y.clamp(0., f32::from(lines) - 0.01);
        (column as usize, line as usize, column.fract() > 0.5)
    };
    mouse(ui, terminal, mode, &response, cell.y, at);

    let painter = ui.painter_at(rect);
    painter.rect_filled(rect, 0, rgb(BACKGROUND));
    let screen = terminal.screen();
    for (row, line) in screen.lines.iter().enumerate() {
        let origin = inner.min + vec2(0., row as f32 * cell.y);
        draw_line(&painter, line, origin, cell, &font);
    }
    if let Some((column, row, shape)) = screen.cursor {
        let origin = inner.min + vec2(column as f32, row as f32) * cell;
        let block = Rect::from_min_size(origin, cell);
        if !active || !ctx.input(|i| i.focused) {
            let stroke = Stroke::new(1_f32, INK_3);
            painter.rect_stroke(block, 0, stroke, egui::StrokeKind::Inside);
        } else {
            let part = match shape {
                Cursor::Block => block,
                Cursor::Beam => block.with_max_x(block.left() + 2.),
                Cursor::Underline => block.with_min_y(block.bottom() - 2.),
            };
            painter.rect_filled(part, 0, INK);
            if shape == Cursor::Block
                && let Some(under) = screen.lines.get(row).and_then(|line| line.get(column))
            {
                let under = Cell {
                    fg: BACKGROUND,
                    ..*under
                };
                draw_text(&painter, &[under], origin, cell, &font);
            }
            ctx.output_mut(|o| {
                o.ime = Some(egui::output::IMEOutput {
                    rect,
                    cursor_rect: block,
                });
            });
        }
    }
    response
}

fn draw_line(painter: &Painter, line: &[Cell], origin: Pos2, cell: egui::Vec2, font: &FontId) {
    let fill = |c: &Cell| {
        if c.selected {
            Some(SELECTION)
        } else {
            c.bg.map(rgb)
        }
    };
    let mut column = 0;
    for run in line.chunk_by(|a, b| fill(a) == fill(b)) {
        if let Some(color) = fill(&run[0]) {
            let min = origin + vec2(column as f32 * cell.x, 0.);
            let size = vec2(run.len() as f32 * cell.x, cell.y);
            painter.rect_filled(Rect::from_min_size(min, size), 0, color);
        }
        column += run.len();
    }
    // Characters from fallback fonts have other widths, so each gets its own position.
    let plain = |c: &Cell| c.c.is_ascii();
    let style = |c: &Cell| (c.fg, c.bold, c.italic, c.underline, c.strike);
    let mut column = 0;
    for run in line.chunk_by(|a, b| plain(a) && plain(b) && style(a) == style(b)) {
        let blank = run.iter().all(|c| c.c == ' ' && !c.underline && !c.strike);
        if !run[0].spacer && !blank {
            let at = origin + vec2(column as f32 * cell.x, 0.);
            draw_text(painter, run, at, cell, font);
        }
        column += run.len();
    }
}

fn draw_text(painter: &Painter, run: &[Cell], at: Pos2, cell: egui::Vec2, font: &FontId) {
    let first = run[0];
    let mut color = rgb(first.fg);
    if first.bold {
        // The bundled font has no bold face.
        color = color.lerp_to_gamma(Color32::WHITE, 0.25);
    }
    let line = |on: bool| {
        if on {
            Stroke::new(1_f32, color)
        } else {
            Stroke::NONE
        }
    };
    let format = TextFormat {
        font_id: font.clone(),
        color,
        italics: first.italic,
        underline: line(first.underline),
        strikethrough: line(first.strike),
        line_height: Some(cell.y),
        ..Default::default()
    };
    let text: String = run.iter().map(|c| c.c).collect();
    let galley = painter.layout_job(LayoutJob::single_section(text, format));
    painter.galley(at, galley, color);
}

fn keyboard(ui: &Ui, terminal: &Terminal, mode: Mode) {
    let events = ui.input(|i| {
        i.filtered_events(&EventFilter {
            tab: true,
            horizontal_arrows: true,
            vertical_arrows: true,
            escape: true,
        })
    });
    let typed = events.iter().any(|e| matches!(e, Event::Text(_)));
    for event in events {
        match event {
            Event::Text(text) => {
                let mut bytes = text.into_bytes();
                if ui.input(|i| i.modifiers.alt && !i.modifiers.ctrl) {
                    bytes.insert(0, 0x1b);
                }
                terminal.input(bytes);
            }
            Event::Ime(egui::ImeEvent::Commit(text)) => terminal.input(text.into_bytes()),
            Event::Paste(text) => terminal.paste(&text),
            // Like other terminals on Windows: copy if something is selected, else interrupt.
            Event::Copy => match terminal.take_selection() {
                Some(text) => ui.ctx().copy_text(text),
                None => terminal.input(vec![3]),
            },
            Event::Cut => terminal.input(vec![0x18]),
            Event::Key {
                key,
                pressed: true,
                modifiers,
                ..
            } => {
                let page = match key {
                    Key::PageUp => 1,
                    Key::PageDown => -1,
                    _ => 0,
                };
                if page != 0 && modifiers.shift && !mode.full_screen {
                    terminal.scroll(page * 20);
                } else if let Some(bytes) = encode(key, modifiers, mode.app_cursor, typed) {
                    terminal.input(bytes);
                }
            }
            _ => {}
        }
    }
}

/// Bytes for a key that produces no text event. `typed` is set if this frame has text.
fn encode(key: Key, modifiers: Modifiers, app_cursor: bool, typed: bool) -> Option<Vec<u8>> {
    let Modifiers {
        alt, ctrl, shift, ..
    } = modifiers;
    let code = 1 + u8::from(shift) + 2 * u8::from(alt) + 4 * u8::from(ctrl);
    let letter = |c: char| {
        Some(match (code, app_cursor) {
            (1, true) => format!("\x1bO{c}"),
            (1, false) => format!("\x1b[{c}"),
            _ => format!("\x1b[1;{code}{c}"),
        })
    };
    let tilde = |n: u8| {
        Some(match code {
            1 => format!("\x1b[{n}~"),
            _ => format!("\x1b[{n};{code}~"),
        })
    };
    let function = |c: char| {
        Some(match code {
            1 => format!("\x1bO{c}"),
            _ => format!("\x1b[1;{code}{c}"),
        })
    };
    let escaped = |text: &str| Some(format!("{}{text}", if alt { "\x1b" } else { "" }));
    let text = match key {
        Key::ArrowUp => letter('A'),
        Key::ArrowDown => letter('B'),
        Key::ArrowRight => letter('C'),
        Key::ArrowLeft => letter('D'),
        Key::Home => letter('H'),
        Key::End => letter('F'),
        Key::Insert => tilde(2),
        Key::Delete => tilde(3),
        Key::PageUp => tilde(5),
        Key::PageDown => tilde(6),
        Key::F1 => function('P'),
        Key::F2 => function('Q'),
        Key::F3 => function('R'),
        Key::F4 => function('S'),
        Key::F5 => tilde(15),
        Key::F6 => tilde(17),
        Key::F7 => tilde(18),
        Key::F8 => tilde(19),
        Key::F9 => tilde(20),
        Key::F10 => tilde(21),
        Key::F11 => tilde(23),
        Key::F12 => tilde(24),
        Key::Enter => escaped("\r"),
        Key::Escape => escaped("\x1b"),
        Key::Tab if shift => Some("\x1b[Z".into()),
        Key::Tab => escaped("\t"),
        Key::Backspace => escaped(if ctrl { "\x08" } else { "\x7f" }),
        Key::Space if ctrl => Some("\0".into()),
        Key::OpenBracket if ctrl => Some("\x1b".into()),
        Key::Backslash if ctrl => Some("\x1c".into()),
        Key::CloseBracket if ctrl => Some("\x1d".into()),
        Key::Slash if ctrl => Some("\x1f".into()),
        _ => {
            let name = key.symbol_or_name().as_bytes();
            let &[byte @ b'A'..=b'Z'] = name else {
                return None;
            };
            if ctrl && !alt {
                Some(char::from(byte - b'@').to_string())
            } else if alt && !ctrl && !typed {
                let byte = if shift {
                    byte
                } else {
                    byte.to_ascii_lowercase()
                };
                Some(format!("\x1b{}", char::from(byte)))
            } else {
                None
            }
        }
    };
    text.map(String::into_bytes)
}

fn mouse(
    ui: &Ui,
    terminal: &Terminal,
    mode: Mode,
    response: &Response,
    line_height: f32,
    at: impl Fn(Pos2) -> (usize, usize, bool),
) {
    let Some(pos) = ui.input(|i| i.pointer.latest_pos()) else {
        return;
    };
    let (column, line, right_half) = at(pos);
    let report = |button: u8, end: char| {
        let text = format!("\x1b[<{button};{};{}{end}", column + 1, line + 1);
        terminal.input(text.into_bytes());
    };
    // Shift keeps the mouse for selecting text, as in other terminals.
    let reports = mode.mouse && !ui.input(|i| i.modifiers.shift);

    if response.contains_pointer() {
        let scroll = ui.input(|i| i.raw_scroll_delta.y) / line_height;
        let rest = response.id.with("scroll");
        let total = scroll + ui.data(|d| d.get_temp::<f32>(rest)).unwrap_or(0.);
        let lines = total.trunc() as i32;
        ui.data_mut(|d| d.insert_temp(rest, total.fract()));
        if lines != 0 {
            if reports {
                for _ in 0..lines.unsigned_abs().min(10) {
                    report(if lines > 0 { 64 } else { 65 }, 'M');
                }
            } else if mode.full_screen {
                let key = if lines > 0 {
                    Key::ArrowUp
                } else {
                    Key::ArrowDown
                };
                if let Some(bytes) = encode(key, Modifiers::NONE, mode.app_cursor, false) {
                    terminal.input(bytes.repeat(lines.unsigned_abs().min(10) as usize));
                }
            } else {
                terminal.scroll(lines);
            }
        }
    }
    if reports {
        let down = response.is_pointer_button_down_on();
        if down && ui.input(|i| i.pointer.primary_pressed()) {
            report(0, 'M');
        } else if response.contains_pointer() && ui.input(|i| i.pointer.primary_released()) {
            report(0, 'm');
        } else if mode.drag && response.dragged() && response.drag_delta() != egui::Vec2::ZERO {
            report(32, 'M');
        }
        return;
    }
    if response.drag_started_by(egui::PointerButton::Primary) {
        let origin = ui.input(|i| i.pointer.press_origin()).unwrap_or(pos);
        let (column, line, right_half) = at(origin);
        terminal.select(column, line, right_half, 1);
    }
    if response.dragged_by(egui::PointerButton::Primary) {
        terminal.select_to(column, line, right_half);
    } else if response.triple_clicked() {
        terminal.select(column, line, right_half, 3);
    } else if response.double_clicked() {
        terminal.select(column, line, right_half, 2);
    } else if response.clicked() {
        terminal.take_selection();
    }
    if response.secondary_clicked() {
        match terminal.take_selection() {
            Some(text) => ui.ctx().copy_text(text),
            None => ui.ctx().send_viewport_cmd(ViewportCommand::RequestPaste),
        }
    }
}

/// A `>_` mark for buttons.
pub fn mark(painter: &Painter, rect: Rect, stroke: Stroke) {
    let c = rect.center();
    let points = [
        pos2(rect.left(), c.y - 4.),
        pos2(rect.left() + 4., c.y),
        pos2(rect.left(), c.y + 4.),
    ];
    painter.line_segment([points[0], points[1]], stroke);
    painter.line_segment([points[1], points[2]], stroke);
    painter.hline(c.x + 0.5..=rect.right(), c.y + 4., stroke);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_use_xterm_sequences() {
        let plain = Modifiers::NONE;
        let key = |key, modifiers, app| encode(key, modifiers, app, false);
        assert_eq!(
            key(Key::ArrowUp, plain, false).as_deref(),
            Some(&b"\x1b[A"[..])
        );
        assert_eq!(
            key(Key::ArrowUp, plain, true).as_deref(),
            Some(&b"\x1bOA"[..])
        );
        assert_eq!(
            key(Key::ArrowLeft, Modifiers::CTRL, true).as_deref(),
            Some(&b"\x1b[1;5D"[..])
        );
        assert_eq!(
            key(Key::C, Modifiers::CTRL, false).as_deref(),
            Some(&[3][..])
        );
        assert_eq!(
            key(Key::F, Modifiers::ALT, false).as_deref(),
            Some(&b"\x1bf"[..])
        );
        assert_eq!(
            key(Key::Backspace, plain, false).as_deref(),
            Some(&[0x7f][..])
        );
        assert_eq!(
            key(Key::Tab, Modifiers::SHIFT, false).as_deref(),
            Some(&b"\x1b[Z"[..])
        );
        // Letters arrive as text events instead.
        assert_eq!(key(Key::A, plain, false), None);
        assert_eq!(encode(Key::F, Modifiers::ALT, false, true), None);
    }
}
