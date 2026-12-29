#![no_std]

extern crate alloc;

use alloc::string::{String, ToString};
use alloc::vec::Vec;

const MAX_ROWS: usize = 100_000;
const MAX_COLUMNS: usize = 16_384;
const MAX_FIELD_BYTES: usize = 16 * 1024 * 1024;
const MAX_CELLS: usize = 4_000_000;

/// A spreadsheet cell value.
#[derive(Clone, Debug, PartialEq)]
pub enum CellValue {
    Empty,
    Text(String),
    Number(f64),
    Formula(String),
}

/// Errors returned while editing a sheet.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SheetError {
    CellOutOfRange,
    LimitExceeded,
}

/// Errors returned by the CSV reader.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CsvError {
    UnclosedQuote,
    UnexpectedQuote,
    InvalidCharacterAfterQuote,
    FieldTooLarge,
    TooManyRows,
    TooManyColumns,
}

/// A sparse-by-row spreadsheet. Unwritten cells consume no memory.
#[derive(Clone, Debug, PartialEq)]
pub struct Sheet {
    name: String,
    rows: Vec<Vec<CellValue>>,
}

impl Sheet {
    pub fn new(name: &str) -> Self {
        Self {
            name: name.to_string(),
            rows: Vec::new(),
        }
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn rename(&mut self, name: &str) {
        self.name = name.to_string();
    }

    pub fn row_count(&self) -> usize {
        self.rows.len()
    }

    pub fn column_count(&self) -> usize {
        self.rows.iter().map(Vec::len).max().unwrap_or(0)
    }

    pub fn get(&self, row: usize, column: usize) -> Option<&CellValue> {
        self.rows.get(row).and_then(|cells| cells.get(column))
    }

    pub fn set(
        &mut self,
        row: usize,
        column: usize,
        value: CellValue,
    ) -> Result<(), SheetError> {
        if row >= MAX_ROWS || column >= MAX_COLUMNS {
            return Err(SheetError::CellOutOfRange);
        }

        let current_cells: usize = self.rows.iter().map(Vec::len).sum();
        let existing_len = self.rows.get(row).map(Vec::len).unwrap_or(0);
        let added_cells = column.saturating_add(1).saturating_sub(existing_len);
        if current_cells.saturating_add(added_cells) > MAX_CELLS {
            return Err(SheetError::LimitExceeded);
        }

        while self.rows.len() <= row {
            self.rows.push(Vec::new());
        }

        let cells = &mut self.rows[row];
        while cells.len() <= column {
            cells.push(CellValue::Empty);
        }

        cells[column] = value;
        Ok(())
    }

    pub fn from_csv(name: &str, source: &str) -> Result<Self, CsvError> {
        let mut sheet = Self::new(name);
        let mut row: Vec<CellValue> = Vec::new();
        let mut field = String::new();
        let mut chars = source.chars().peekable();
        let mut quoted = false;
        let mut after_quote = false;
        let mut row_has_data = false;

        while let Some(character) = chars.next() {
            if quoted {
                if character == '"' {
                    if chars.peek() == Some(&'"') {
                        chars.next();
                        field.push('"');
                    } else {
                        quoted = false;
                        after_quote = true;
                    }
                } else {
                    field.push(character);
                }
            } else if after_quote {
                match character {
                    ',' => {
                        push_csv_field(&mut row, &mut field)?;
                        after_quote = false;
                        row_has_data = true;
                    }
                    '\n' => {
                        push_csv_field(&mut row, &mut field)?;
                        push_csv_row(&mut sheet, &mut row)?;
                        after_quote = false;
                        row_has_data = false;
                    }
                    '\r' => {
                        if chars.peek() == Some(&'\n') {
                            chars.next();
                        }
                        push_csv_field(&mut row, &mut field)?;
                        push_csv_row(&mut sheet, &mut row)?;
                        after_quote = false;
                        row_has_data = false;
                    }
                    ' ' | '\t' => {}
                    _ => return Err(CsvError::InvalidCharacterAfterQuote),
                }
            } else {
                match character {
                    '"' if field.is_empty() => {
                        quoted = true;
                        row_has_data = true;
                    }
                    '"' => return Err(CsvError::UnexpectedQuote),
                    ',' => {
                        push_csv_field(&mut row, &mut field)?;
                        row_has_data = true;
                    }
                    '\n' => {
                        push_csv_field(&mut row, &mut field)?;
                        push_csv_row(&mut sheet, &mut row)?;
                        row_has_data = false;
                    }
                    '\r' => {
                        if chars.peek() == Some(&'\n') {
                            chars.next();
                        }
                        push_csv_field(&mut row, &mut field)?;
                        push_csv_row(&mut sheet, &mut row)?;
                        row_has_data = false;
                    }
                    _ => {
                        field.push(character);
                        row_has_data = true;
                    }
                }
            }

            if field.len() > MAX_FIELD_BYTES {
                return Err(CsvError::FieldTooLarge);
            }
        }

        if quoted {
            return Err(CsvError::UnclosedQuote);
        }

        if row_has_data || !field.is_empty() || !row.is_empty() || after_quote {
            push_csv_field(&mut row, &mut field)?;
            push_csv_row(&mut sheet, &mut row)?;
        }

        Ok(sheet)
    }

    pub fn to_csv(&self) -> String {
        let mut output = String::new();

        for (row_index, row) in self.rows.iter().enumerate() {
            if row_index > 0 {
                output.push('\n');
            }

            for (column_index, cell) in row.iter().enumerate() {
                if column_index > 0 {
                    output.push(',');
                }

                let value = match cell {
                    CellValue::Empty => String::new(),
                    CellValue::Text(text) | CellValue::Formula(text) => text.clone(),
                    CellValue::Number(number) => number.to_string(),
                };

                write_csv_field(&mut output, &value);
            }
        }

        output
    }
}

fn push_csv_field(
    row: &mut Vec<CellValue>,
    field: &mut String,
) -> Result<(), CsvError> {
    if row.len() >= MAX_COLUMNS {
        return Err(CsvError::TooManyColumns);
    }
    row.push(parse_cell_value(field));
    field.clear();
    Ok(())
}

fn push_csv_row(sheet: &mut Sheet, row: &mut Vec<CellValue>) -> Result<(), CsvError> {
    if sheet.rows.len() >= MAX_ROWS {
        return Err(CsvError::TooManyRows);
    }

    sheet.rows.push(core::mem::take(row));
    Ok(())
}

fn parse_cell_value(field: &str) -> CellValue {
    if field.is_empty() {
        CellValue::Empty
    } else if field.starts_with('=') {
        CellValue::Formula(field.to_string())
    } else if let Ok(number) = field.parse::<f64>() {
        if number.is_finite() {
            CellValue::Number(number)
        } else {
            CellValue::Text(field.to_string())
        }
    } else {
        CellValue::Text(field.to_string())
    }
}

fn write_csv_field(output: &mut String, value: &str) {
    let needs_quotes = value.contains(',')
        || value.contains('"')
        || value.contains('\n')
        || value.contains('\r');

    if needs_quotes {
        output.push('"');
        for character in value.chars() {
            if character == '"' {
                output.push('"');
            }
            output.push(character);
        }
        output.push('"');
    } else {
        output.push_str(value);
    }
}

/// A collection of worksheets.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Workbook {
    sheets: Vec<Sheet>,
}

impl Workbook {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn sheets(&self) -> &[Sheet] {
        &self.sheets
    }

    pub fn add_sheet(&mut self, sheet: Sheet) {
        self.sheets.push(sheet);
    }

    pub fn sheet(&self, index: usize) -> Option<&Sheet> {
        self.sheets.get(index)
    }

    pub fn sheet_mut(&mut self, index: usize) -> Option<&mut Sheet> {
        self.sheets.get_mut(index)
    }
}

#[cfg(test)]
mod tests {
    use super::{CellValue, CsvError, Sheet, SheetError, Workbook};

    #[test]
    fn imports_basic_csv() {
        let sheet = Sheet::from_csv("Data", "Name,Age\nAda,36\nLinus,55").unwrap();

        assert_eq!(sheet.name(), "Data");
        assert_eq!(sheet.row_count(), 3);
        assert_eq!(sheet.get(0, 0), Some(&CellValue::Text("Name".into())));
        assert_eq!(sheet.get(1, 1), Some(&CellValue::Number(36.0)));
    }

    #[test]
    fn parses_quoted_commas_and_escaped_quotes() {
        let sheet = Sheet::from_csv("Quotes", "Name,Note\nAda,\"Hello, \"\"Rust\"\"\"").unwrap();

        assert_eq!(
            sheet.get(1, 1),
            Some(&CellValue::Text("Hello, \"Rust\"".into()))
        );
        assert_eq!(sheet.to_csv(), "Name,Note\nAda,\"Hello, \"\"Rust\"\"\"");
    }

    #[test]
    fn handles_utf8_and_crlf() {
        let sheet = Sheet::from_csv("Лист", "Город,Страна\r\nПермь,Россия\r\n").unwrap();

        assert_eq!(
            sheet.get(1, 0),
            Some(&CellValue::Text("Пермь".into()))
        );
        assert_eq!(sheet.row_count(), 2);
    }

    #[test]
    fn rejects_unclosed_quotes() {
        assert_eq!(
            Sheet::from_csv("Bad", "value\n\"unfinished"),
            Err(CsvError::UnclosedQuote)
        );
    }

    #[test]
    fn rejects_quote_inside_unquoted_field() {
        assert_eq!(
            Sheet::from_csv("Bad", "abc\"def"),
            Err(CsvError::UnexpectedQuote)
        );
    }

    #[test]
    fn checks_cell_bounds() {
        let mut sheet = Sheet::new("Data");
        assert_eq!(
            sheet.set(100_000, 0, CellValue::Empty),
            Err(SheetError::CellOutOfRange)
        );
    }

    #[test]
    fn supports_workbooks_with_multiple_sheets() {
        let mut workbook = Workbook::new();
        workbook.add_sheet(Sheet::new("First"));
        workbook.add_sheet(Sheet::new("Second"));

        assert_eq!(workbook.sheets().len(), 2);
        assert_eq!(workbook.sheet(1).unwrap().name(), "Second");
    }
}
