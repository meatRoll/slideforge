//! Expand PPTD's sparse rows into the grid required by DrawingML tables.

use super::{Cell, Table};

#[derive(Clone, Copy)]
pub(crate) struct CellPosition<'a> {
    pub cell: &'a Cell,
    pub row: usize,
    pub column: usize,
    pub row_span: usize,
    pub column_span: usize,
}

pub(crate) fn cell_grid(table: &Table) -> Result<Vec<Vec<Option<CellPosition<'_>>>>, String> {
    let height = table.row_heights.len();
    let width = table.column_widths.len();
    if table.rows.len() != height {
        return Err(format!(
            "has {} rows of data but {height} rowHeights",
            table.rows.len()
        ));
    }

    let mut grid = vec![vec![None; width]; height];
    for (row, cells) in table.rows.iter().enumerate() {
        let mut next_column = 0;
        for cell in cells {
            let Some(column) = (next_column..width).find(|&column| grid[row][column].is_none())
            else {
                return Err(format!(
                    "row {} has more cells than available columns",
                    row + 1
                ));
            };
            let row_span = cell.row_span.unwrap_or(1) as usize;
            let column_span = cell.col_span.unwrap_or(1) as usize;
            let location = format!("row {}, column {}", row + 1, column + 1);
            if row_span == 0 || column_span == 0 {
                return Err(format!("{location} has a zero cell span"));
            }
            if row_span > height - row || column_span > width - column {
                return Err(format!("{location} has a cell span outside the table"));
            }
            let position = CellPosition {
                cell,
                row,
                column,
                row_span,
                column_span,
            };
            for grid_row in &mut grid[row..row + row_span] {
                for slot in &mut grid_row[column..column + column_span] {
                    if slot.is_some() {
                        return Err(format!(
                            "{location} has a cell span overlapping another merge"
                        ));
                    }
                    *slot = Some(position);
                }
            }
            next_column = column + column_span;
        }
    }
    Ok(grid)
}
