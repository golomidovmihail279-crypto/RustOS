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


/// Errors produced by the lightweight spreadsheet formula evaluator.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FormulaError {
    Syntax,
    InvalidReference,
    NonNumericValue,
    CircularReference,
    DivisionByZero,
    UnsupportedFunction,
    RangeTooLarge,
    EvaluationDepthExceeded,
    NonFiniteResult,
    NoValues,
}

const MAX_FORMULA_DEPTH: usize = 128;

impl Sheet {
    /// Evaluates a numeric cell or formula at a zero-based row and column.
    ///
    /// Formula references use normal spreadsheet coordinates, such as A1 and C4.
    /// Supported functions: SUM, AVERAGE, COUNT, MIN, and MAX.
    pub fn evaluate_cell(&self, row: usize, column: usize) -> Result<f64, FormulaError> {
        let mut evaluation_stack = Vec::new();
        self.evaluate_cell_inner(row, column, &mut evaluation_stack)
    }

    fn evaluate_cell_inner(
        &self,
        row: usize,
        column: usize,
        evaluation_stack: &mut Vec<(usize, usize)>,
    ) -> Result<f64, FormulaError> {
        if row >= MAX_ROWS || column >= MAX_COLUMNS {
            return Err(FormulaError::InvalidReference);
        }

        let cell = self
            .get(row, column)
            .ok_or(FormulaError::InvalidReference)?;

        match cell {
            CellValue::Empty => Ok(0.0),
            CellValue::Number(number) => {
                if number.is_finite() {
                    Ok(*number)
                } else {
                    Err(FormulaError::NonFiniteResult)
                }
            }
            CellValue::Text(_) => Err(FormulaError::NonNumericValue),
            CellValue::Formula(formula) => {
                if evaluation_stack.contains(&(row, column)) {
                    return Err(FormulaError::CircularReference);
                }
                if evaluation_stack.len() >= MAX_FORMULA_DEPTH {
                    return Err(FormulaError::EvaluationDepthExceeded);
                }

                evaluation_stack.push((row, column));
                let expression = formula.strip_prefix('=').unwrap_or(formula);
                let result = {
                    let mut parser = FormulaParser {
                        input: expression.as_bytes(),
                        position: 0,
                        sheet: self,
                        evaluation_stack,
                        depth: 0,
                    };
                    parser.parse_complete()
                };
                evaluation_stack.pop();
                result
            }
        }
    }

    fn read_numeric_cell(
        &self,
        row: usize,
        column: usize,
        evaluation_stack: &mut Vec<(usize, usize)>,
    ) -> Result<Option<f64>, FormulaError> {
        if row >= MAX_ROWS || column >= MAX_COLUMNS {
            return Err(FormulaError::InvalidReference);
        }

        match self.get(row, column) {
            None | Some(CellValue::Empty) | Some(CellValue::Text(_)) => Ok(None),
            Some(CellValue::Number(number)) => {
                if number.is_finite() {
                    Ok(Some(*number))
                } else {
                    Err(FormulaError::NonFiniteResult)
                }
            }
            Some(CellValue::Formula(_)) => self
                .evaluate_cell_inner(row, column, evaluation_stack)
                .map(Some),
        }
    }
}

#[derive(Clone, Copy)]
enum FormulaValue {
    Number(f64),
    Range {
        first_row: usize,
        first_column: usize,
        last_row: usize,
        last_column: usize,
    },
}

struct FormulaParser<'source, 'sheet> {
    input: &'source [u8],
    position: usize,
    sheet: &'sheet Sheet,
    evaluation_stack: &'sheet mut Vec<(usize, usize)>,
    depth: usize,
}

impl FormulaParser<'_, '_> {
    fn parse_complete(&mut self) -> Result<f64, FormulaError> {
        let value = self.parse_expression()?;
        self.skip_whitespace();

        if self.position != self.input.len() {
            return Err(FormulaError::Syntax);
        }

        match value {
            FormulaValue::Number(number) => Ok(number),
            FormulaValue::Range { .. } => Err(FormulaError::Syntax),
        }
    }

    fn parse_expression(&mut self) -> Result<FormulaValue, FormulaError> {
        let mut left = self.parse_term()?;

        loop {
            self.skip_whitespace();
            let operator = match self.input.get(self.position) {
                Some(b'+') => b'+',
                Some(b'-') => b'-',
                _ => break,
            };
            self.position += 1;

            let right = self.parse_term()?;
            let left_number = formula_scalar(left)?;
            let right_number = formula_scalar(right)?;
            let result = if operator == b'+' {
                left_number + right_number
            } else {
                left_number - right_number
            };

            if !result.is_finite() {
                return Err(FormulaError::NonFiniteResult);
            }
            left = FormulaValue::Number(result);
        }

        Ok(left)
    }

    fn parse_term(&mut self) -> Result<FormulaValue, FormulaError> {
        let mut left = self.parse_unary()?;

        loop {
            self.skip_whitespace();
            let operator = match self.input.get(self.position) {
                Some(b'*') => b'*',
                Some(b'/') => b'/',
                _ => break,
            };
            self.position += 1;

            let right = self.parse_unary()?;
            let left_number = formula_scalar(left)?;
            let right_number = formula_scalar(right)?;

            if operator == b'/' && right_number == 0.0 {
                return Err(FormulaError::DivisionByZero);
            }

            let result = if operator == b'*' {
                left_number * right_number
            } else {
                left_number / right_number
            };

            if !result.is_finite() {
                return Err(FormulaError::NonFiniteResult);
            }
            left = FormulaValue::Number(result);
        }

        Ok(left)
    }

    fn parse_unary(&mut self) -> Result<FormulaValue, FormulaError> {
        self.skip_whitespace();
        let mut negative = false;

        loop {
            match self.input.get(self.position) {
                Some(b'+') => self.position += 1,
                Some(b'-') => {
                    negative = !negative;
                    self.position += 1;
                }
                _ => break,
            }
            self.skip_whitespace();
        }

        let value = self.parse_primary()?;
        if !negative {
            return Ok(value);
        }

        match value {
            FormulaValue::Number(number) => Ok(FormulaValue::Number(-number)),
            FormulaValue::Range { .. } => Err(FormulaError::Syntax),
        }
    }

    fn parse_primary(&mut self) -> Result<FormulaValue, FormulaError> {
        self.skip_whitespace();

        match self.input.get(self.position).copied() {
            Some(b'(') => {
                self.position += 1;
                self.enter_depth()?;
                let result = self.parse_expression();
                self.leave_depth();

                let value = result?;
                self.expect(b')')?;
                Ok(value)
            }
            Some(byte) if byte.is_ascii_digit() || byte == b'.' => {
                self.parse_number().map(FormulaValue::Number)
            }
            Some(byte) if byte.is_ascii_alphabetic() => {
                let identifier = self.parse_identifier()?;
                self.skip_whitespace();

                if self.input.get(self.position) == Some(&b'(') {
                    self.position += 1;
                    return self.parse_function(&identifier);
                }

                let (first_row, first_column) =
                    parse_cell_reference(&identifier).ok_or(FormulaError::InvalidReference)?;

                if self.consume(b':') {
                    let end_identifier = self.parse_identifier()?;
                    let (last_row, last_column) = parse_cell_reference(&end_identifier)
                        .ok_or(FormulaError::InvalidReference)?;

                    let top = first_row.min(last_row);
                    let bottom = first_row.max(last_row);
                    let left = first_column.min(last_column);
                    let right = first_column.max(last_column);
                    let height = bottom - top + 1;
                    let width = right - left + 1;

                    if height.saturating_mul(width) > MAX_CELLS {
                        return Err(FormulaError::RangeTooLarge);
                    }

                    Ok(FormulaValue::Range {
                        first_row: top,
                        first_column: left,
                        last_row: bottom,
                        last_column: right,
                    })
                } else {
                    let number = self
                        .sheet
                        .read_numeric_cell(
                            first_row,
                            first_column,
                            self.evaluation_stack,
                        )?
                        .unwrap_or(0.0);
                    Ok(FormulaValue::Number(number))
                }
            }
            _ => Err(FormulaError::Syntax),
        }
    }

    fn parse_function(&mut self, name: &str) -> Result<FormulaValue, FormulaError> {
        self.enter_depth()?;
        let result = self.parse_function_arguments(name);
        self.leave_depth();
        result.map(FormulaValue::Number)
    }

    fn parse_function_arguments(&mut self, name: &str) -> Result<f64, FormulaError> {
        let mut arguments = Vec::new();

        if self.consume(b')') {
            return self.calculate_function(name, &arguments);
        }

        loop {
            arguments.push(self.parse_expression()?);

            if self.consume(b')') {
                break;
            }
            self.expect(b',')?;
        }

        self.calculate_function(name, &arguments)
    }

    fn calculate_function(
        &mut self,
        name: &str,
        arguments: &[FormulaValue],
    ) -> Result<f64, FormulaError> {
        if !["SUM", "AVERAGE", "COUNT", "MIN", "MAX"]
            .iter()
            .any(|supported| name.eq_ignore_ascii_case(supported))
        {
            return Err(FormulaError::UnsupportedFunction);
        }

        let mut sum = 0.0_f64;
        let mut count = 0_usize;
        let mut minimum: Option<f64> = None;
        let mut maximum: Option<f64> = None;

        for argument in arguments {
            match *argument {
                FormulaValue::Number(number) => {
                    accumulate_formula_number(
                        number,
                        &mut sum,
                        &mut count,
                        &mut minimum,
                        &mut maximum,
                    )?;
                }
                FormulaValue::Range {
                    first_row,
                    first_column,
                    last_row,
                    last_column,
                } => {
                    for row in first_row..=last_row {
                        for column in first_column..=last_column {
                            if let Some(number) = self.sheet.read_numeric_cell(
                                row,
                                column,
                                self.evaluation_stack,
                            )? {
                                accumulate_formula_number(
                                    number,
                                    &mut sum,
                                    &mut count,
                                    &mut minimum,
                                    &mut maximum,
                                )?;
                            }
                        }
                    }
                }
            }
        }

        if name.eq_ignore_ascii_case("SUM") {
            Ok(sum)
        } else if name.eq_ignore_ascii_case("COUNT") {
            Ok(count as f64)
        } else if name.eq_ignore_ascii_case("AVERAGE") && count > 0 {
            Ok(sum / count as f64)
        } else if name.eq_ignore_ascii_case("MIN") && count > 0 {
            Ok(minimum.unwrap_or(0.0))
        } else if name.eq_ignore_ascii_case("MAX") && count > 0 {
            Ok(maximum.unwrap_or(0.0))
        } else if name.eq_ignore_ascii_case("AVERAGE")
            || name.eq_ignore_ascii_case("MIN")
            || name.eq_ignore_ascii_case("MAX")
        {
            Err(FormulaError::NoValues)
        } else {
            Err(FormulaError::UnsupportedFunction)
        }
    }

    fn parse_number(&mut self) -> Result<f64, FormulaError> {
        let start = self.position;
        let mut digits = 0_usize;

        while self
            .input
            .get(self.position)
            .is_some_and(u8::is_ascii_digit)
        {
            self.position += 1;
            digits += 1;
        }

        if self.input.get(self.position) == Some(&b'.') {
            self.position += 1;
            while self
                .input
                .get(self.position)
                .is_some_and(u8::is_ascii_digit)
            {
                self.position += 1;
                digits += 1;
            }
        }

        if digits == 0 {
            return Err(FormulaError::Syntax);
        }

        if matches!(self.input.get(self.position), Some(b'e' | b'E')) {
            self.position += 1;

            if matches!(self.input.get(self.position), Some(b'+' | b'-')) {
                self.position += 1;
            }

            let exponent_start = self.position;
            while self
                .input
                .get(self.position)
                .is_some_and(u8::is_ascii_digit)
            {
                self.position += 1;
            }

            if exponent_start == self.position {
                return Err(FormulaError::Syntax);
            }
        }

        let source = core::str::from_utf8(&self.input[start..self.position])
            .map_err(|_| FormulaError::Syntax)?;
        let number = source.parse::<f64>().map_err(|_| FormulaError::Syntax)?;

        if number.is_finite() {
            Ok(number)
        } else {
            Err(FormulaError::NonFiniteResult)
        }
    }

    fn parse_identifier(&mut self) -> Result<String, FormulaError> {
        let start = self.position;

        while self
            .input
            .get(self.position)
            .is_some_and(u8::is_ascii_alphabetic)
        {
            self.position += 1;
        }
        while self
            .input
            .get(self.position)
            .is_some_and(u8::is_ascii_digit)
        {
            self.position += 1;
        }

        if start == self.position {
            return Err(FormulaError::Syntax);
        }

        let value = core::str::from_utf8(&self.input[start..self.position])
            .map_err(|_| FormulaError::Syntax)?;
        Ok(value.to_string())
    }

    fn enter_depth(&mut self) -> Result<(), FormulaError> {
        if self.depth >= MAX_FORMULA_DEPTH {
            return Err(FormulaError::EvaluationDepthExceeded);
        }
        self.depth += 1;
        Ok(())
    }

    fn leave_depth(&mut self) {
        self.depth = self.depth.saturating_sub(1);
    }

    fn skip_whitespace(&mut self) {
        while self
            .input
            .get(self.position)
            .is_some_and(u8::is_ascii_whitespace)
        {
            self.position += 1;
        }
    }

    fn consume(&mut self, expected: u8) -> bool {
        self.skip_whitespace();

        if self.input.get(self.position) == Some(&expected) {
            self.position += 1;
            true
        } else {
            false
        }
    }

    fn expect(&mut self, expected: u8) -> Result<(), FormulaError> {
        if self.consume(expected) {
            Ok(())
        } else {
            Err(FormulaError::Syntax)
        }
    }
}

fn formula_scalar(value: FormulaValue) -> Result<f64, FormulaError> {
    match value {
        FormulaValue::Number(number) => Ok(number),
        FormulaValue::Range { .. } => Err(FormulaError::Syntax),
    }
}

fn accumulate_formula_number(
    number: f64,
    sum: &mut f64,
    count: &mut usize,
    minimum: &mut Option<f64>,
    maximum: &mut Option<f64>,
) -> Result<(), FormulaError> {
    if !number.is_finite() {
        return Err(FormulaError::NonFiniteResult);
    }

    *sum += number;
    if !sum.is_finite() {
        return Err(FormulaError::NonFiniteResult);
    }

    *count = (*count).saturating_add(1);
    *minimum = Some(match *minimum {
        Some(current) => current.min(number),
        None => number,
    });
    *maximum = Some(match *maximum {
        Some(current) => current.max(number),
        None => number,
    });
    Ok(())
}

fn parse_cell_reference(identifier: &str) -> Option<(usize, usize)> {
    let bytes = identifier.as_bytes();
    let letters_end = bytes.iter().take_while(|byte| byte.is_ascii_alphabetic()).count();

    if letters_end == 0 || letters_end == bytes.len() {
        return None;
    }

    let mut column = 0_usize;
    for byte in &bytes[..letters_end] {
        let letter = byte.to_ascii_uppercase();
        let digit = usize::from(letter.checked_sub(b'A')?) + 1;
        column = column.checked_mul(26)?.checked_add(digit)?;
    }

    let mut row = 0_usize;
    for byte in &bytes[letters_end..] {
        if !byte.is_ascii_digit() {
            return None;
        }
        row = row
            .checked_mul(10)?
            .checked_add(usize::from(*byte - b'0'))?;
    }

    if row == 0 || row > MAX_ROWS || column == 0 || column > MAX_COLUMNS {
        return None;
    }

    Some((row - 1, column - 1))
}

#[cfg(test)]
mod formula_tests {
    use alloc::string::ToString;
    use super::{CellValue, FormulaError, Sheet};

    fn set_number(sheet: &mut Sheet, row: usize, column: usize, value: f64) {
        sheet
            .set(row, column, CellValue::Number(value))
            .expect("valid test cell");
    }

    fn set_formula(sheet: &mut Sheet, row: usize, column: usize, formula: &str) {
        sheet
            .set(row, column, CellValue::Formula(formula.to_string()))
            .expect("valid test cell");
    }

    #[test]
    fn evaluates_arithmetic_with_normal_precedence() {
        let mut sheet = Sheet::new("Math");
        set_formula(&mut sheet, 0, 0, "=1+2*3");
        set_formula(&mut sheet, 0, 1, "=(1+2)*3");
        set_formula(&mut sheet, 0, 2, "=-2*3");

        assert_eq!(sheet.evaluate_cell(0, 0), Ok(7.0));
        assert_eq!(sheet.evaluate_cell(0, 1), Ok(9.0));
        assert_eq!(sheet.evaluate_cell(0, 2), Ok(-6.0));
    }

    #[test]
    fn evaluates_cell_references_and_nested_functions() {
        let mut sheet = Sheet::new("References");
        set_number(&mut sheet, 0, 0, 2.0);
        set_number(&mut sheet, 1, 0, 3.0);
        set_formula(&mut sheet, 0, 1, "=A1+A2*2");
        set_formula(&mut sheet, 1, 1, "=SUM(A1:A2,MAX(A1,A2))");

        assert_eq!(sheet.evaluate_cell(0, 1), Ok(8.0));
        assert_eq!(sheet.evaluate_cell(1, 1), Ok(8.0));
    }

    #[test]
    fn evaluates_range_functions_and_skips_text_cells() {
        let mut sheet = Sheet::new("Functions");
        set_number(&mut sheet, 0, 0, 2.0);
        sheet
            .set(1, 0, CellValue::Text("note".to_string()))
            .expect("valid test cell");
        set_number(&mut sheet, 2, 0, 6.0);
        set_formula(&mut sheet, 0, 1, "=SUM(A1:A3)");
        set_formula(&mut sheet, 1, 1, "=AVERAGE(A1:A3)");
        set_formula(&mut sheet, 2, 1, "=COUNT(A1:A3)");
        set_formula(&mut sheet, 3, 1, "=MIN(A1:A3)");
        set_formula(&mut sheet, 4, 1, "=MAX(A1:A3)");

        assert_eq!(sheet.evaluate_cell(0, 1), Ok(8.0));
        assert_eq!(sheet.evaluate_cell(1, 1), Ok(4.0));
        assert_eq!(sheet.evaluate_cell(2, 1), Ok(2.0));
        assert_eq!(sheet.evaluate_cell(3, 1), Ok(2.0));
        assert_eq!(sheet.evaluate_cell(4, 1), Ok(6.0));
    }

    #[test]
    fn reports_division_by_zero_and_unknown_functions() {
        let mut sheet = Sheet::new("Errors");
        set_formula(&mut sheet, 0, 0, "=10/0");
        set_formula(&mut sheet, 0, 1, "=NOT_A_FUNCTION(1)");

        assert_eq!(
            sheet.evaluate_cell(0, 0),
            Err(FormulaError::DivisionByZero)
        );
        assert_eq!(
            sheet.evaluate_cell(0, 1),
            Err(FormulaError::UnsupportedFunction)
        );
    }

    #[test]
    fn detects_direct_and_indirect_circular_references() {
        let mut sheet = Sheet::new("Cycles");
        set_formula(&mut sheet, 0, 0, "=A1");
        set_formula(&mut sheet, 0, 1, "=C1");
        set_formula(&mut sheet, 0, 2, "=B1");

        assert_eq!(
            sheet.evaluate_cell(0, 0),
            Err(FormulaError::CircularReference)
        );
        assert_eq!(
            sheet.evaluate_cell(0, 1),
            Err(FormulaError::CircularReference)
        );
    }

    #[test]
    fn rejects_invalid_and_out_of_bounds_references() {
        let mut sheet = Sheet::new("Invalid");
        set_formula(&mut sheet, 0, 0, "=A0+1");
        set_formula(&mut sheet, 0, 1, "=XFE1");

        assert_eq!(
            sheet.evaluate_cell(0, 0),
            Err(FormulaError::InvalidReference)
        );
        assert_eq!(
            sheet.evaluate_cell(0, 1),
            Err(FormulaError::InvalidReference)
        );
    }
}
