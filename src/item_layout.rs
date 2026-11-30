use std::ops::Range;

use cosmic::iced::{Point, Rectangle, Size};

const OVERSCAN_ROWS: usize = 2;

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum ItemLayout {
    List {
        inset: f32,
        width: f32,
        height: f32,
    },
    Grid {
        inset: f32,
        width: f32,
        height: f32,
        column_spacing: f32,
        row_spacing: f32,
        columns: usize,
        desktop_rows: Option<usize>,
    },
}

impl ItemLayout {
    pub(crate) fn position(self, index: usize) -> (usize, usize) {
        match self {
            Self::List { .. } => (index, 0),
            Self::Grid {
                columns,
                desktop_rows: Some(rows),
                ..
            } => {
                let capacity = columns * rows;
                let page = index / capacity;
                let in_page = index % capacity;
                (page * rows + in_page % rows, in_page / rows)
            }
            Self::Grid { columns, .. } => (index / columns, index % columns),
        }
    }

    pub(crate) fn rect(self, row: usize, column: usize) -> Rectangle {
        match self {
            Self::List {
                inset,
                width,
                height,
            } => Rectangle::new(
                Point::new(inset, row as f32 * self.row_pitch()),
                Size::new(width, height),
            ),
            Self::Grid {
                inset,
                width,
                height,
                column_spacing,
                ..
            } => Rectangle::new(
                Point::new(
                    inset + column as f32 * (width + column_spacing),
                    inset + row as f32 * self.row_pitch(),
                ),
                Size::new(width, height),
            ),
        }
    }

    pub(crate) fn row_pitch(self) -> f32 {
        match self {
            Self::List { height, .. } => height + 1.0,
            Self::Grid {
                height,
                row_spacing,
                ..
            } => height + row_spacing,
        }
    }

    pub(crate) fn rows(self, items: usize) -> usize {
        match self {
            Self::List { .. } => items,
            Self::Grid {
                columns,
                desktop_rows: Some(rows),
                ..
            } => {
                let capacity = columns * rows;
                (items / capacity) * rows + (items % capacity).min(rows)
            }
            Self::Grid { columns, .. } => items.div_ceil(columns),
        }
    }

    pub(crate) fn content_height(self, rows: usize) -> f32 {
        if rows == 0 {
            return 0.0;
        }
        let rect = self.rect(rows - 1, 0);
        let bottom = rect.y + rect.height;
        match self {
            Self::List { .. } => bottom,
            Self::Grid { inset, .. } => bottom + inset,
        }
    }

    pub(crate) fn viewport_rows(self, scroll: f32, height: f32, rows: usize) -> Range<usize> {
        let scroll = scroll.clamp(0.0, (self.content_height(rows) - height).max(0.0));
        let pitch = self.row_pitch();
        let first = ((scroll / pitch).floor() as usize)
            .saturating_sub(OVERSCAN_ROWS)
            .min(rows);
        let end = (((scroll + height) / pitch).ceil() as usize)
            .saturating_add(OVERSCAN_ROWS)
            .clamp(first, rows);
        first..end
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn list_viewport_work_is_independent_of_directory_size() {
        let list = ItemLayout::List {
            inset: 12.0,
            width: 900.0,
            height: 31.0,
        };
        for rows in [1_000, 10_000, 100_000] {
            let range = list.viewport_rows(400.0 * 32.0, 640.0, rows);
            assert_eq!(range, 398..422);
            assert_eq!(list.rect(400, 0).y, 12_800.0);
            assert_eq!(list.content_height(rows), (rows * 32 - 1) as f32);
        }
        assert_eq!(list.viewport_rows(f32::MAX, 640.0, 1_000), 977..1_000);
        assert_eq!(list.viewport_rows(0.0, 0.0, 1), 0..1);
        assert_eq!(list.viewport_rows(0.0, 800.0, 0), 0..0);
    }

    #[test]
    fn computes_grid_rows_and_desktop_column_major_positions() {
        let grid = |desktop_rows| ItemLayout::Grid {
            inset: 8.0,
            width: 120.0,
            height: 100.0,
            column_spacing: 10.0,
            row_spacing: 8.0,
            columns: 4,
            desktop_rows,
        };
        let normal = grid(None);
        assert_eq!(normal.position(5), (1, 1));
        assert_eq!(normal.rows(1_001), 251);
        assert_eq!(normal.rect(1, 1).x, 138.0);
        assert_eq!(normal.rect(1, 1).y, 116.0);

        let desktop = grid(Some(3));
        assert_eq!(desktop.position(5), (2, 1));
        assert_eq!(desktop.rows(12), 3);
        assert_eq!(desktop.position(13), (4, 0));
        assert_eq!(desktop.rows(14), 5);
    }
}
