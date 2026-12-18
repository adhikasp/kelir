//! The agent's markdown, rendered into styled rows.
//! Three pieces, each testable alone:

use super::*;

// ------------------------------------------------------------------ tables

/// A table, boxed when it fits and as plain `a | b | c` rows when it does not
/// (narrow panes and wide records), per's rule.
pub(crate) fn render_table(
    table: &TableState,
    layout: Layout,
    glyphs: crate::tui::theme::Glyphs,
) -> Vec<Row> {
    let columns = table
        .body
        .iter()
        .chain(std::iter::once(&table.head))
        .map(Vec::len)
        .max()
        .unwrap_or(0);
    if columns == 0 {
        return Vec::new();
    }
    let mut widths = vec![1usize; columns];
    for (index, cell) in table.head.iter().enumerate() {
        widths[index] = widths[index].max(cell_width(cell));
    }
    for row in &table.body {
        for (index, cell) in row.iter().enumerate() {
            widths[index] = widths[index].max(cell_width(cell));
        }
    }
    let boxed = layout.width >= 30;
    // Total width a boxed table needs: the borders, the padding and the cells.
    let borders = if boxed {
        columns * 3 + 1
    } else {
        columns * 3 - 1
    };
    if boxed && widths.iter().sum::<usize>() + borders <= layout.width {
        boxed_table(table, &widths, glyphs)
    } else {
        // Shrink the widest columns first, down to 4 columns each.
        let mut widths = widths.clone();
        let budget = layout.width.saturating_sub(borders);
        while widths.iter().sum::<usize>() > budget {
            let Some((index, _)) = widths
                .iter()
                .enumerate()
                .filter(|(_, width)| **width > 4)
                .max_by_key(|(_, width)| **width)
            else {
                break;
            };
            widths[index] -= 1;
        }
        if boxed && widths.iter().sum::<usize>() + borders <= layout.width {
            boxed_table(table, &widths, glyphs)
        } else {
            plain_table(table, layout.width, glyphs)
        }
    }
}

fn cell_width(cell: &[Run]) -> usize {
    cell.iter().map(|run| text_width(&run.text)).sum()
}

fn boxed_table(
    table: &TableState,
    widths: &[usize],
    glyphs: crate::tui::theme::Glyphs,
) -> Vec<Row> {
    let pieces = glyphs.table();
    let mut rows = Vec::new();
    rows.push(border(widths, pieces.tl, pieces.tm, pieces.tr, pieces.h));
    if !table.head.is_empty() {
        rows.extend(table_row(
            &table.head,
            widths,
            pieces.v,
            Some(Tone::Strong),
            glyphs,
        ));
        rows.push(border(widths, pieces.ml, pieces.mm, pieces.mr, pieces.h));
    }
    for row in &table.body {
        rows.extend(table_row(row, widths, pieces.v, None, glyphs));
    }
    rows.push(border(widths, pieces.bl, pieces.bm, pieces.br, pieces.h));
    rows
}

fn border(widths: &[usize], left: char, mid: char, right: char, horizontal: char) -> Row {
    let mut text = String::new();
    text.push(left);
    for (index, width) in widths.iter().enumerate() {
        text.push_str(&horizontal.to_string().repeat(width + 2));
        text.push(if index + 1 == widths.len() {
            right
        } else {
            mid
        });
    }
    Row::plain(text, Tone::Dim)
}

/// One table record as one or more rows: a cell wraps inside its column, so a
/// long description stays readable and the borders of every column line up.
/// The record is as tall as its tallest cell; a shorter cell is blank below.
fn table_row(
    cells: &[Vec<Run>],
    widths: &[usize],
    separator: char,
    tone: Option<Tone>,
    glyphs: crate::tui::theme::Glyphs,
) -> Vec<Row> {
    let wrapped: Vec<(Tone, Vec<String>)> = widths
        .iter()
        .enumerate()
        .map(|(index, width)| {
            let cell = cells.get(index).map(Vec::as_slice).unwrap_or(&[]);
            let cell_tone = tone
                .or_else(|| cell.first().map(|run| run.tone))
                .unwrap_or(Tone::Prose);
            (cell_tone, wrap_cell(cell, *width, cell_tone, glyphs))
        })
        .collect();
    let height = wrapped
        .iter()
        .map(|(_, lines)| lines.len())
        .max()
        .unwrap_or(1)
        .max(1);
    (0..height)
        .map(|line| {
            let mut runs = vec![Run::new(separator.to_string(), Tone::Dim)];
            for (index, (cell_tone, lines)) in wrapped.iter().enumerate() {
                let text = lines.get(line).map_or("", String::as_str);
                let pad = widths[index].saturating_sub(text_width(text));
                runs.push(Run::new(format!(" {text}{} ", " ".repeat(pad)), *cell_tone));
                runs.push(Run::new(separator.to_string(), Tone::Dim));
            }
            Row { runs }
        })
        .collect()
}

/// The visual lines of one cell, wrapped to `width` columns. A cell is never
/// cut to make the table narrow: the table grows a row instead. Only a glyph
/// wider than the whole column (two columns of CJK in a one-column cell) is
/// clipped, because there is no room for it.
fn wrap_cell(
    cell: &[Run],
    width: usize,
    tone: Tone,
    glyphs: crate::tui::theme::Glyphs,
) -> Vec<String> {
    let width = width.max(1);
    let mut text = String::new();
    for run in cell {
        text.push_str(&run.text);
    }
    let text = text.replace('\n', " ");
    let runs = [Run::new(text, tone)];
    wrap_runs(&[], &[], &runs, width)
        .iter()
        .map(|row| clip_columns(row.text().trim_end(), width, glyphs.ellipsis()))
        .collect()
}

/// No borders: `a | b | c` with a bold header row. A cell wraps inside its
/// column so a long record reads whole at 40 columns; one record is one or
/// more rows.
fn plain_table(table: &TableState, width: usize, glyphs: crate::tui::theme::Glyphs) -> Vec<Row> {
    if width < 8 {
        // Below a single cell plus one separator there is no table to show:
        // the row's text wrapped as a paragraph is the honest degradation.
        let mut rows = Vec::new();
        for cells in std::iter::once(&table.head).chain(table.body.iter()) {
            let mut text = String::new();
            for cell in cells {
                for run in cell {
                    text.push_str(&run.text);
                }
                text.push(' ');
            }
            let text = text.trim_end().replace('\n', " ");
            let tone = cells
                .first()
                .and_then(|cell| cell.first())
                .map_or(Tone::Prose, |run| run.tone);
            rows.extend(wrap_runs(&[], &[], &[Run::new(text, tone)], width.max(1)));
        }
        return rows;
    }
    plain_table_rows(table, width, glyphs)
}

fn plain_table_rows(
    table: &TableState,
    width: usize,
    glyphs: crate::tui::theme::Glyphs,
) -> Vec<Row> {
    // The cells and the ` | ` between them must fit the pane, not the other way round: a fixed minimum
    // cell width made a 3-column table one column too wide at narrow widths.
    let separators = 3usize;
    let mut columns = table
        .body
        .iter()
        .chain(std::iter::once(&table.head))
        .map(Vec::len)
        .max()
        .unwrap_or(0)
        .max(1);
    // As many columns as fit with at least two columns of text each; one when
    // even that is too wide.
    while columns > 1 && columns * 2 + (columns - 1) * separators > width {
        columns -= 1;
    }
    let budget = width
        .saturating_sub((columns - 1) * separators)
        .max(columns);
    let each = (budget / columns).max(1);
    let mut rows = Vec::new();
    for (cells, strong) in
        std::iter::once((&table.head, true)).chain(table.body.iter().map(|row| (row, false)))
    {
        let mut start = 0;
        while start < cells.len() {
            let end = crate::util::bounds::group_end(cells.len(), start, columns);
            rows.extend(plain_row(&cells[start..end], each, strong, glyphs));
            start = end;
        }
    }
    rows
}

/// One borderless record as one or more rows, each cell wrapped to `each`
/// columns and padded so the ` | ` separators line up down the block.
fn plain_row(
    cells: &[Vec<Run>],
    each: usize,
    strong: bool,
    glyphs: crate::tui::theme::Glyphs,
) -> Vec<Row> {
    let wrapped: Vec<(Tone, Vec<String>)> = cells
        .iter()
        .map(|cell| {
            let tone = if strong {
                Tone::Strong
            } else {
                cell.first().map(|run| run.tone).unwrap_or(Tone::Prose)
            };
            (tone, wrap_cell(cell, each, tone, glyphs))
        })
        .collect();
    let height = wrapped
        .iter()
        .map(|(_, lines)| lines.len())
        .max()
        .unwrap_or(1)
        .max(1);
    (0..height)
        .map(|line| {
            let mut runs = Vec::new();
            for (index, (tone, lines)) in wrapped.iter().enumerate() {
                if index > 0 {
                    runs.push(Run::new(" | ", Tone::Dim));
                }
                let text = lines.get(line).map_or("", String::as_str);
                let pad = each.saturating_sub(text_width(text));
                runs.push(Run::new(format!("{text}{}", " ".repeat(pad)), *tone));
            }
            let mut row = Row { runs };
            trim_end(&mut row);
            row
        })
        .collect()
}
