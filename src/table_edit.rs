//! Pure model behind the table editor: parse a GFM table, change it, write it
//! back as tidy, aligned Markdown. No GTK here, so it is unit-tested without a
//! display. `table_dialog.rs` is the interactive front end.

use crate::markdown_render::{
    alignment_of, delimiter_cell, is_delimiter_row, pad, split_row, Align,
};

/// A table as a grid. `rows[0]` is the header; every row has `align.len()`
/// cells. Cell text is stored *unescaped* (a literal `|`), and escaped again
/// when the table is written out.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Table {
    pub align: Vec<Align>,
    pub rows: Vec<Vec<String>>,
}

fn unescape(cell: &str) -> String {
    cell.replace("\\|", "|")
}

fn escape(cell: &str) -> String {
    // A newline cannot live in a pipe-table cell; `<br>` is the GFM answer.
    cell.replace('|', "\\|").replace(['\r', '\n'], " ")
}

impl Table {
    /// A blank table: one header row and `rows` body rows.
    pub fn blank(rows: usize, cols: usize) -> Self {
        let cols = cols.max(1);
        Self {
            align: vec![Align::None; cols],
            rows: vec![vec![String::new(); cols]; rows.max(1) + 1],
        }
    }

    pub fn cols(&self) -> usize {
        self.align.len()
    }

    /// Parse the source of one table block (header, delimiter row, body).
    pub fn parse(src: &str) -> Option<Self> {
        let mut lines = src.lines().filter(|l| !l.trim().is_empty());
        let header = lines.next()?;
        let delimiter = lines.next()?;
        if !header.contains('|') || !is_delimiter_row(delimiter) {
            return None;
        }
        let cols = split_row(header).len();
        let aligns: Vec<Align> = split_row(delimiter)
            .iter()
            .map(|c| alignment_of(c))
            .collect();
        if cols == 0 || aligns.len() != cols {
            return None;
        }
        let mut table = Self {
            align: aligns,
            rows: vec![split_row(header).iter().map(|c| unescape(c)).collect()],
        };
        for line in lines {
            table
                .rows
                .push(split_row(line).iter().map(|c| unescape(c)).collect());
        }
        table.normalise();
        Some(table)
    }

    /// Tab- or comma-separated text (what spreadsheets put on the clipboard)
    /// becomes a table whose first line is the header. Needs at least two
    /// cells somewhere, otherwise it is just text.
    pub fn from_tsv(text: &str) -> Option<Self> {
        let text = text.replace("\r\n", "\n");
        let lines: Vec<&str> = text.trim_end_matches('\n').split('\n').collect();
        let sep = if lines.iter().any(|l| l.contains('\t')) {
            '\t'
        } else {
            return None;
        };
        let rows: Vec<Vec<String>> = lines
            .iter()
            .map(|l| l.split(sep).map(|c| c.trim().to_string()).collect())
            .collect();
        // A real grid: at least two rows and columns, every row the same width.
        // (Tab-indented code must not turn into a table.)
        let cols = rows.first()?.len();
        if cols < 2 || rows.len() < 2 || rows.iter().any(|r| r.len() != cols) {
            return None;
        }
        let mut table = Self {
            align: vec![Align::None; cols],
            rows,
        };
        table.normalise();
        Some(table)
    }

    /// Make every row exactly as wide as the table; guarantee a header row.
    pub fn normalise(&mut self) {
        let cols = self.align.len().max(1);
        self.align.resize(cols, Align::None);
        if self.rows.is_empty() {
            self.rows.push(Vec::new());
        }
        for row in &mut self.rows {
            row.resize(cols, String::new());
        }
    }

    /// Write the table as aligned Markdown, without a trailing newline.
    pub fn to_markdown(&self) -> String {
        let cells: Vec<Vec<String>> = self
            .rows
            .iter()
            .map(|r| r.iter().map(|c| escape(c.trim())).collect())
            .collect();
        let mut widths = vec![3usize; self.cols()];
        for row in &cells {
            for (w, cell) in widths.iter_mut().zip(row) {
                *w = (*w).max(cell.chars().count());
            }
        }
        let line = |row: &[String]| {
            let mut s = String::from("|");
            for (c, w) in widths.iter().enumerate() {
                s.push(' ');
                s.push_str(&pad(
                    row.get(c).map_or("", String::as_str),
                    *w,
                    self.align[c],
                ));
                s.push_str(" |");
            }
            s
        };
        let mut out = vec![line(&cells[0])];
        let mut rule = String::from("|");
        for (c, w) in widths.iter().enumerate() {
            rule.push(' ');
            rule.push_str(&delimiter_cell(*w, self.align[c]));
            rule.push_str(" |");
        }
        out.push(rule);
        out.extend(cells[1..].iter().map(|r| line(r)));
        out.join("\n")
    }

    // ---- structure -------------------------------------------------------

    /// Insert an empty body row so it ends up at index `at` (1 = right under
    /// the header). Clamped; the header row is never displaced.
    pub fn insert_row(&mut self, at: usize) {
        let at = at.clamp(1, self.rows.len());
        self.rows.insert(at, vec![String::new(); self.cols()]);
    }

    /// Delete a body row. The header and the last body row are kept.
    pub fn delete_row(&mut self, at: usize) -> bool {
        if at == 0 || at >= self.rows.len() || self.rows.len() <= 2 {
            return false;
        }
        self.rows.remove(at);
        true
    }

    /// Move a body row up (`-1`) or down (`+1`). Returns its new index.
    pub fn move_row(&mut self, at: usize, delta: isize) -> Option<usize> {
        let to = at.checked_add_signed(delta)?;
        if at == 0 || to == 0 || to >= self.rows.len() || at >= self.rows.len() {
            return None;
        }
        self.rows.swap(at, to);
        Some(to)
    }

    pub fn insert_col(&mut self, at: usize) {
        let at = at.min(self.cols());
        self.align.insert(at, Align::None);
        for row in &mut self.rows {
            row.insert(at, String::new());
        }
    }

    /// Delete a column; the last remaining column is kept.
    pub fn delete_col(&mut self, at: usize) -> bool {
        if self.cols() <= 1 || at >= self.cols() {
            return false;
        }
        self.align.remove(at);
        for row in &mut self.rows {
            row.remove(at);
        }
        true
    }

    pub fn move_col(&mut self, at: usize, delta: isize) -> Option<usize> {
        let to = at.checked_add_signed(delta)?;
        if to >= self.cols() || at >= self.cols() {
            return None;
        }
        self.align.swap(at, to);
        for row in &mut self.rows {
            row.swap(at, to);
        }
        Some(to)
    }

    /// Spread pasted spreadsheet text over the grid starting at `(row, col)`,
    /// growing the table when the paste is bigger. Returns `false` when the
    /// text is a single value (the caller then pastes it as plain text).
    pub fn paste_tsv(&mut self, row: usize, col: usize, text: &str) -> bool {
        let text = text.replace("\r\n", "\n");
        let lines: Vec<&str> = text.trim_end_matches('\n').split('\n').collect();
        if lines.len() < 2 && !text.contains('\t') {
            return false;
        }
        for (dr, line) in lines.iter().enumerate() {
            while row + dr >= self.rows.len() {
                self.insert_row(self.rows.len());
            }
            for (dc, cell) in line.split('\t').enumerate() {
                while col + dc >= self.cols() {
                    self.insert_col(self.cols());
                }
                self.rows[row + dr][col + dc] = cell.trim().to_string();
            }
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SRC: &str = "| Name | Qty |\n|:-----|----:|\n| Apple | 3 |\n| Pear | 12 |";

    #[test]
    fn parses_header_alignment_and_rows() {
        let t = Table::parse(SRC).unwrap();
        assert_eq!(t.align, vec![Align::Left, Align::Right]);
        assert_eq!(t.rows.len(), 3);
        assert_eq!(t.rows[0], vec!["Name", "Qty"]);
        assert_eq!(t.rows[2], vec!["Pear", "12"]);
    }

    #[test]
    fn writes_aligned_markdown() {
        let t = Table::parse(SRC).unwrap();
        assert_eq!(
            t.to_markdown(),
            "| Name  | Qty |\n| :---- | --: |\n| Apple |   3 |\n| Pear  |  12 |"
        );
    }

    #[test]
    fn output_parses_back_to_the_same_table() {
        let t = Table::parse(SRC).unwrap();
        assert_eq!(Table::parse(&t.to_markdown()).unwrap(), t);
    }

    #[test]
    fn pipes_in_cells_survive_a_round_trip() {
        let mut t = Table::blank(1, 2);
        t.rows[1][0] = "a|b".into();
        let md = t.to_markdown();
        assert!(md.contains("a\\|b"));
        assert_eq!(Table::parse(&md).unwrap().rows[1][0], "a|b");
    }

    #[test]
    fn rejects_text_that_is_not_a_table() {
        assert!(Table::parse("just a line").is_none());
        assert!(Table::parse("a | b\nno rule here").is_none());
    }

    #[test]
    fn short_and_long_rows_are_normalised() {
        let t = Table::parse("| A | B |\n|---|---|\n| 1 |\n| 1 | 2 | 3 |").unwrap();
        assert!(t.rows.iter().all(|r| r.len() == 2));
    }

    #[test]
    fn rows_can_be_inserted_deleted_and_moved() {
        let mut t = Table::parse(SRC).unwrap();
        t.insert_row(1);
        assert_eq!(t.rows.len(), 4);
        assert_eq!(t.rows[1], vec!["", ""]);
        assert!(t.delete_row(1));
        assert_eq!(t.move_row(2, -1), Some(1));
        assert_eq!(t.rows[1][0], "Pear");
        assert_eq!(t.move_row(1, -1), None, "header stays put");
        assert_eq!(t.move_row(0, 1), None);
    }

    #[test]
    fn header_and_last_row_cannot_be_deleted() {
        let mut t = Table::blank(1, 2);
        assert!(!t.delete_row(0));
        assert!(!t.delete_row(1));
    }

    #[test]
    fn columns_can_be_inserted_deleted_and_moved() {
        let mut t = Table::parse(SRC).unwrap();
        t.insert_col(1);
        assert_eq!(t.cols(), 3);
        assert_eq!(t.rows[0], vec!["Name", "", "Qty"]);
        assert_eq!(t.move_col(2, -1), Some(1));
        assert_eq!(t.align, vec![Align::Left, Align::Right, Align::None]);
        assert!(t.delete_col(1));
        assert!(t.delete_col(1));
        assert!(!t.delete_col(0), "the last column is kept");
    }

    #[test]
    fn spreadsheet_text_becomes_a_table() {
        let t = Table::from_tsv("Name\tQty\r\nApple\t3\r\nPear\t12\r\n").unwrap();
        assert_eq!(t.rows.len(), 3);
        assert_eq!(t.rows[2], vec!["Pear", "12"]);
        assert!(Table::from_tsv("one plain line").is_none());
        assert!(Table::from_tsv("line one\nline two").is_none());
        assert!(
            Table::from_tsv("a\tb").is_none(),
            "a single row is not a table"
        );
        assert!(
            Table::from_tsv("a\tb\n\tc\td\te").is_none(),
            "ragged text is code"
        );
    }

    #[test]
    fn pasting_into_the_grid_grows_it() {
        let mut t = Table::blank(1, 1);
        assert!(t.paste_tsv(1, 0, "a\tb\nc\td\ne\tf"));
        assert_eq!(t.cols(), 2);
        assert_eq!(t.rows.len(), 4);
        assert_eq!(t.rows[3], vec!["e", "f"]);
        assert!(!t.paste_tsv(1, 0, "single value"));
    }
}
