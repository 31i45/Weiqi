use crate::{Color, Point};

/// 围棋棋盘，使用一维 `Vec<Option<Color>>` 存储（`index = y * size + x`）。
#[derive(Debug, Clone)]
pub struct Board {
    size: u8,
    cells: Vec<Option<Color>>,
}

impl Board {
    /// 创建一块空棋盘；尺寸由 [`GameConfig`](crate::GameConfig) 负责校验。
    pub(crate) fn empty(size: u8) -> Self {
        let cells = vec![None; usize::from(size) * usize::from(size)];
        Self { size, cells }
    }

    #[must_use]
    pub const fn size(&self) -> u8 {
        self.size
    }

    /// 读取交叉点上的棋子；越界返回 `None`。
    #[must_use]
    pub fn get(&self, p: Point) -> Option<Color> {
        self.index(p)
            .and_then(|index| self.cells.get(index).copied().flatten())
    }

    /// 返回星位（5 路及以上按通用规则计算，最多 9 个）。
    #[must_use]
    pub fn star_points(&self) -> Vec<Point> {
        let Some(coords) = star_axis(self.size) else {
            return Vec::new();
        };
        let mut points = Vec::with_capacity(coords.len() * coords.len());
        for y in coords {
            for x in coords {
                points.push(Point::new(x, y));
            }
        }
        points
    }

    /// 把交叉点转换为线性下标；越界返回 `None`。
    pub(crate) fn index(&self, p: Point) -> Option<usize> {
        if p.x < self.size && p.y < self.size {
            Some(usize::from(p.y) * usize::from(self.size) + usize::from(p.x))
        } else {
            None
        }
    }

    pub(crate) fn cells(&self) -> &[Option<Color>] {
        &self.cells
    }

    pub(crate) fn set_cells(&mut self, cells: Vec<Option<Color>>) {
        self.cells = cells;
    }
}

/// 星位坐标轴：`[edge, center, far]`（去重后升序）。
///
/// 5 路以下没有星位；5–19 路按传统星位，21 路及以上外扩到 4 线。
pub(crate) fn star_axis(size: u8) -> Option<[u8; 3]> {
    if size < 5 {
        return None;
    }
    let edge = if size >= 21 {
        4
    } else if size >= 13 {
        3
    } else if size >= 7 {
        2
    } else {
        1
    };
    Some([edge, size / 2, size - 1 - edge])
}

/// 返回四个相邻点的线性下标（越界的相邻点被省略）。
///
/// 要求 `size > 0` 且 `index < size * size`。
pub(crate) fn neighbors(index: usize, size: usize) -> [Option<usize>; 4] {
    let x = index % size;
    let y = index / size;
    let mut result = [None; 4];
    if y > 0 {
        result[0] = Some(index - size);
    }
    if y + 1 < size {
        result[1] = Some(index + size);
    }
    if x > 0 {
        result[2] = Some(index - 1);
    }
    if x + 1 < size {
        result[3] = Some(index + 1);
    }
    result
}

/// 把线性下标还原为交叉点。
pub(crate) fn point_from_index(index: usize, size: u8) -> Point {
    let size = usize::from(size);
    if size == 0 {
        return Point::new(0, 0);
    }
    Point::new((index % size) as u8, (index / size) as u8)
}

/// 计算 `start` 所在连通块的全部棋子及其气数。
///
/// 若 `start` 为空点或越界，返回空块与 0 气。
pub(crate) fn group_and_liberties(
    cells: &[Option<Color>],
    size: usize,
    start: usize,
) -> (Vec<usize>, usize) {
    if size == 0 {
        return (Vec::new(), 0);
    }
    let Some(color) = cells.get(start).copied().flatten() else {
        return (Vec::new(), 0);
    };
    let mut visited = vec![false; cells.len()];
    let mut counted = vec![false; cells.len()];
    let mut stack = vec![start];
    visited[start] = true;
    let mut group = Vec::new();
    let mut liberties = 0usize;
    while let Some(index) = stack.pop() {
        group.push(index);
        for neighbor in neighbors(index, size) {
            let Some(neighbor) = neighbor else {
                continue;
            };
            match cells[neighbor] {
                None => {
                    if !counted[neighbor] {
                        counted[neighbor] = true;
                        liberties += 1;
                    }
                }
                Some(stone) if stone == color => {
                    if !visited[neighbor] {
                        visited[neighbor] = true;
                        stack.push(neighbor);
                    }
                }
                Some(_) => {}
            }
        }
    }
    (group, liberties)
}
