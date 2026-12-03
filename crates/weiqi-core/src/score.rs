use std::collections::BTreeSet;

use crate::board::{neighbors, point_from_index};
use crate::{Color, EndReason, Point};

/// 数子结果（中国规则区域法 / 日本规则数目法）。
#[derive(Debug, Clone, PartialEq)]
pub struct Score {
    pub black: f32,
    pub white: f32,
    /// 平局为 `None`。
    pub winner: Option<Color>,
    pub black_stones: u32,
    pub white_stones: u32,
    pub black_territory: u32,
    pub white_territory: u32,
    /// 黑方提子数（日本规则下含被判死的白子）。
    pub black_prisoners: u32,
    /// 白方提子数（日本规则下含被判死的黑子）。
    pub white_prisoners: u32,
}

/// 终局结果与终局时刻的分数快照。
#[derive(Debug, Clone, PartialEq)]
pub struct GameResult {
    pub winner: Option<Color>,
    pub reason: EndReason,
    pub score: Score,
}

/// 按区域法计算分数：双方棋子数 + 仅被单色包围的空点，白方加贴目。
///
/// 提子数只填入 `*_prisoners` 供展示，不计入分数。
pub(crate) fn area_score(
    cells: &[Option<Color>],
    size: u8,
    komi: f32,
    captures: (u32, u32),
) -> Score {
    let (black_stones, white_stones) = stone_counts(cells);
    let (black_territory, white_territory) = territory(cells, size);
    let black = black_stones as f32 + black_territory as f32;
    let white = white_stones as f32 + white_territory as f32 + komi;
    Score {
        black,
        white,
        winner: winner_of(black, white),
        black_stones,
        white_stones,
        black_territory,
        white_territory,
        black_prisoners: captures.0,
        white_prisoners: captures.1,
    }
}

/// 按数目法计算分数：先移除双方约定的死子，再数地域，分数 = 地域 + 提子（含死子）+ 贴目。
///
/// `dead_stones` 中与实际棋子位置相符的点才算作死子；死白子记入黑方提子，
/// 死黑子记入白方提子。被双方共同包围的空区（双活公气）不计分。
pub(crate) fn japanese_score(
    cells: &[Option<Color>],
    size: u8,
    komi: f32,
    captures: (u32, u32),
    dead_stones: &BTreeSet<Point>,
) -> Score {
    let size_usize = usize::from(size);
    let mut work = cells.to_vec();
    let mut black_prisoners = captures.0;
    let mut white_prisoners = captures.1;
    for &point in dead_stones {
        if point.x >= size || point.y >= size {
            continue;
        }
        let index = usize::from(point.y) * size_usize + usize::from(point.x);
        match work.get(index).copied().flatten() {
            Some(Color::White) => {
                black_prisoners += 1;
                work[index] = None;
            }
            Some(Color::Black) => {
                white_prisoners += 1;
                work[index] = None;
            }
            None => {}
        }
    }

    let (black_stones, white_stones) = stone_counts(&work);
    let (black_territory, white_territory) = territory(&work, size);
    let black = black_territory as f32 + black_prisoners as f32;
    let white = white_territory as f32 + white_prisoners as f32 + komi;
    Score {
        black,
        white,
        winner: winner_of(black, white),
        black_stones,
        white_stones,
        black_territory,
        white_territory,
        black_prisoners,
        white_prisoners,
    }
}

fn winner_of(black: f32, white: f32) -> Option<Color> {
    if black > white {
        Some(Color::Black)
    } else if white > black {
        Some(Color::White)
    } else {
        None
    }
}

fn stone_counts(cells: &[Option<Color>]) -> (u32, u32) {
    let mut black = 0u32;
    let mut white = 0u32;
    for cell in cells {
        match cell {
            Some(Color::Black) => black += 1,
            Some(Color::White) => white += 1,
            None => {}
        }
    }
    (black, white)
}

/// 统计仅被单色包围的空点；被双方共同包围的空区为中立点。
fn territory(cells: &[Option<Color>], size: u8) -> (u32, u32) {
    let mut black_territory = 0u32;
    let mut white_territory = 0u32;
    for (_, color) in territory_points(cells, size) {
        match color {
            Color::Black => black_territory += 1,
            Color::White => white_territory += 1,
        }
    }
    (black_territory, white_territory)
}

/// 返回归属明确的空点及其颜色（双活公气不计），坐标行优先。
///
/// 与 [`area_score`]/[`japanese_score`] 使用同一套地域判定，供棋盘可视化。
pub(crate) fn territory_points(cells: &[Option<Color>], size: u8) -> Vec<(Point, Color)> {
    let size = usize::from(size);
    let mut points = Vec::new();
    let mut visited = vec![false; cells.len()];
    for (index, cell) in cells.iter().enumerate() {
        if cell.is_some() || visited[index] {
            continue;
        }
        let mut stack = vec![index];
        visited[index] = true;
        let mut region = Vec::new();
        let mut borders_black = false;
        let mut borders_white = false;
        while let Some(current) = stack.pop() {
            region.push(current);
            for neighbor in neighbors(current, size) {
                let Some(neighbor) = neighbor else {
                    continue;
                };
                match cells[neighbor] {
                    Some(Color::Black) => borders_black = true,
                    Some(Color::White) => borders_white = true,
                    None => {
                        if !visited[neighbor] {
                            visited[neighbor] = true;
                            stack.push(neighbor);
                        }
                    }
                }
            }
        }
        let color = match (borders_black, borders_white) {
            (true, false) => Some(Color::Black),
            (false, true) => Some(Color::White),
            _ => None,
        };
        if let Some(color) = color {
            for index in region {
                let x = (index % size) as u8;
                let y = (index / size) as u8;
                points.push((Point::new(x, y), color));
            }
        }
    }
    points
}

/// 保守的本地死子提议：只标记无眼、被单一对方颜色围住且对方气数占优的棋块。
///
/// 这是计分阶段的辅助建议，不是死活证明：宁可漏判，也不把可能活的棋判死。
/// 纯函数，不读时钟、环境或文件；`size == 0` 或 `cells.len() != size * size`
/// 时返回空集合。
pub(crate) fn suggested_dead_stones(cells: &[Option<Color>], size: u8) -> BTreeSet<Point> {
    let size_usize = usize::from(size);
    if size_usize == 0 || cells.len() != size_usize * size_usize {
        return BTreeSet::new();
    }
    let mut seen = vec![false; cells.len()];
    let mut dead = BTreeSet::new();
    for start in 0..cells.len() {
        if cells[start].is_none() || seen[start] {
            continue;
        }
        let group = stone_group(cells, size_usize, start, &mut seen);
        if group_is_trapped(cells, size_usize, &group, cells[start]) {
            for index in group {
                dead.insert(point_from_index(index, size));
            }
        }
    }
    dead
}

/// 从 `start` 泛洪收集同色连通块，并在 `seen` 中标记。
fn stone_group(
    cells: &[Option<Color>],
    size: usize,
    start: usize,
    seen: &mut [bool],
) -> Vec<usize> {
    let color = cells[start];
    let mut group = Vec::new();
    let mut stack = vec![start];
    seen[start] = true;
    while let Some(index) = stack.pop() {
        group.push(index);
        for neighbor in neighbors(index, size).into_iter().flatten() {
            if !seen[neighbor] && cells[neighbor] == color {
                seen[neighbor] = true;
                stack.push(neighbor);
            }
        }
    }
    group
}

/// 与棋块相邻的不同空点数。
fn liberty_count(cells: &[Option<Color>], size: usize, group: &[usize]) -> usize {
    let mut counted = vec![false; cells.len()];
    let mut liberties = 0;
    for &index in group {
        for neighbor in neighbors(index, size).into_iter().flatten() {
            if cells[neighbor].is_none() && !counted[neighbor] {
                counted[neighbor] = true;
                liberties += 1;
            }
        }
    }
    liberties
}

/// 泛洪一个空区域，标记其全部空点，并返回边界上的棋子下标。
fn empty_region_border(
    cells: &[Option<Color>],
    size: usize,
    start: usize,
    visited: &mut [bool],
) -> Vec<usize> {
    let mut border = vec![false; cells.len()];
    let mut stack = vec![start];
    visited[start] = true;
    while let Some(index) = stack.pop() {
        for neighbor in neighbors(index, size).into_iter().flatten() {
            match cells[neighbor] {
                None => {
                    if !visited[neighbor] {
                        visited[neighbor] = true;
                        stack.push(neighbor);
                    }
                }
                Some(_) => border[neighbor] = true,
            }
        }
    }
    border
        .iter()
        .enumerate()
        .filter_map(|(index, &is_border)| is_border.then_some(index))
        .collect()
}

/// 棋块是否在棋盘边缘。
fn on_edge(index: usize, size: usize) -> bool {
    let x = index % size;
    let y = index / size;
    x == 0 || y == 0 || x + 1 == size || y + 1 == size
}

/// 棋块在指定区域之外的气数。
fn liberty_count_outside(
    cells: &[Option<Color>],
    size: usize,
    group: &[usize],
    region: &[bool],
) -> usize {
    let mut counted = vec![false; cells.len()];
    let mut liberties = 0;
    for &index in group {
        for neighbor in neighbors(index, size).into_iter().flatten() {
            if cells[neighbor].is_none() && !region[neighbor] && !counted[neighbor] {
                counted[neighbor] = true;
                liberties += 1;
            }
        }
    }
    liberties
}

/// 判断棋块是否满足保守死子条件：无眼、被对方围住、且所有相邻对方棋块气数更多。
///
/// 「被围住」除了要求相邻空区域只剩对方棋子，还要检查把棋块移除后的整片区域：
/// - 不接触棋盘边缘：视为对方的内圈（例如大眼里的孤子）；
/// - 接触棋盘边缘：围住它的对方棋块必须在边缘至少占两个点，并且在区域外仍有
///   至少两口气。这样才不会把空盘或开阔地里的一颗孤子误判成死子。
fn group_is_trapped(
    cells: &[Option<Color>],
    size: usize,
    group: &[usize],
    color: Option<Color>,
) -> bool {
    let Some(color) = color else {
        return false;
    };
    let mut in_group = vec![false; cells.len()];
    for &index in group {
        in_group[index] = true;
    }

    // 每个相邻空区域都必须是对方边界；眼位或自己的地盘直接排除。
    let mut visited = vec![false; cells.len()];
    for &index in group {
        for neighbor in neighbors(index, size).into_iter().flatten() {
            if cells[neighbor].is_some() || visited[neighbor] {
                continue;
            }
            let border = empty_region_border(cells, size, neighbor, &mut visited);
            let mut has_opponent = false;
            for &stone in &border {
                match cells[stone] {
                    Some(owner) if owner == color => {
                        if !in_group[stone] {
                            return false;
                        }
                    }
                    Some(_) => has_opponent = true,
                    None => {}
                }
            }
            if !has_opponent {
                return false;
            }
        }
    }

    // 移除棋块后的整片区域：棋块本身加上经棋块连通的空区域。
    let mut region = vec![false; cells.len()];
    let mut stack = group.to_vec();
    for &index in group {
        region[index] = true;
    }
    while let Some(index) = stack.pop() {
        for neighbor in neighbors(index, size).into_iter().flatten() {
            if !region[neighbor] && cells[neighbor].is_none() {
                region[neighbor] = true;
                stack.push(neighbor);
            }
        }
    }
    let touches_edge = region
        .iter()
        .enumerate()
        .any(|(index, &inside)| inside && on_edge(index, size));

    let mut opponent_border = vec![false; cells.len()];
    for index in 0..cells.len() {
        if !region[index] || cells[index].is_some() {
            continue;
        }
        for neighbor in neighbors(index, size).into_iter().flatten() {
            if cells[neighbor].is_some() && !in_group[neighbor] {
                opponent_border[neighbor] = true;
            }
        }
    }

    let own_liberties = liberty_count(cells, size, group);
    let mut seen_opponent = vec![false; cells.len()];
    let mut border_edge_points = 0usize;
    let mut weak_border = false;
    let mut has_border = false;
    for root in 0..cells.len() {
        if !opponent_border[root] || seen_opponent[root] {
            continue;
        }
        has_border = true;
        let chain = stone_group(cells, size, root, &mut seen_opponent);
        // 气数不占优时可能是双活、对杀或征子，交给 KataGo 或人工判断。
        if liberty_count(cells, size, &chain) <= own_liberties {
            return false;
        }
        if liberty_count_outside(cells, size, &chain, &region) < 2 {
            weak_border = true;
        }
        border_edge_points += chain.iter().filter(|&&index| on_edge(index, size)).count();
    }
    if !has_border {
        return false;
    }
    if touches_edge && (weak_border || border_edge_points < 2) {
        return false;
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(x: u8, y: u8) -> Point {
        Point::new(x, y)
    }

    /// 5x5：黑墙 x=1、白墙 x=3。x=0 为黑地域，x=2 为双活公气，x=4 为白地域。
    fn split_board() -> Vec<Option<Color>> {
        let mut cells = vec![None; 25];
        for y in 0..5u8 {
            cells[usize::from(y) * 5 + 1] = Some(Color::Black);
            cells[usize::from(y) * 5 + 3] = Some(Color::White);
        }
        cells
    }

    #[test]
    fn chinese_area_score_ignores_prisoners() {
        let score = area_score(&split_board(), 5, 0.0, (3, 4));
        assert_eq!(score.black_stones, 5);
        assert_eq!(score.white_stones, 5);
        assert_eq!(score.black_territory, 5);
        assert_eq!(score.white_territory, 5);
        // 提子只展示，不计入分数。
        assert_eq!(score.black_prisoners, 3);
        assert_eq!(score.white_prisoners, 4);
        assert_eq!(score.black, 10.0);
        assert_eq!(score.white, 10.0);
        assert_eq!(score.winner, None);
    }

    #[test]
    fn mutual_empty_region_is_neutral() {
        // 中间 x=2 的空列同时接触黑白两墙，属中立点。
        let score = area_score(&split_board(), 5, 0.0, (0, 0));
        assert_eq!(score.black_territory, 5);
        assert_eq!(score.white_territory, 5);
        // 5 个中立点不计入任何一方。
        assert_eq!(score.black + score.white, 20.0);
    }

    #[test]
    fn japanese_dead_white_stone_becomes_black_prisoner() {
        let mut cells = split_board();
        // 在黑色地域 x=0 内放一颗死白子，判死后被黑方提走。
        cells[2 * 5] = Some(Color::White);
        let mut dead = BTreeSet::new();
        dead.insert(p(0, 2));

        let score = japanese_score(&cells, 5, 0.0, (0, 0), &dead);
        // 死子移除后 x=0 仍是黑地域 5，外加 1 颗死白子作为黑方提子。
        assert_eq!(score.black_territory, 5);
        assert_eq!(score.white_territory, 5);
        assert_eq!(score.black_prisoners, 1);
        assert_eq!(score.white_prisoners, 0);
        assert_eq!(score.black, 6.0);
        assert_eq!(score.white, 5.0);
        assert_eq!(score.winner, Some(Color::Black));

        // 未标记死子时，该黑地域内混入白子，白方地域不变而黑方无提子。
        let live = japanese_score(&cells, 5, 0.0, (0, 0), &BTreeSet::new());
        assert_eq!(live.black_prisoners, 0);
        assert_eq!(live.black_territory, 0);
    }

    #[test]
    fn japanese_dead_black_stone_becomes_white_prisoner() {
        let mut cells = split_board();
        // 在白方地域 x=4 内放一颗死黑子，判死后被白方提走。
        cells[2 * 5 + 4] = Some(Color::Black);
        let mut dead = BTreeSet::new();
        dead.insert(p(4, 2));

        let score = japanese_score(&cells, 5, 0.0, (0, 0), &dead);
        assert_eq!(score.white_territory, 5);
        assert_eq!(score.black_territory, 5);
        assert_eq!(score.white_prisoners, 1);
        assert_eq!(score.black_prisoners, 0);
        assert_eq!(score.black, 5.0);
        assert_eq!(score.white, 6.0);
        assert_eq!(score.winner, Some(Color::White));
    }

    #[test]
    fn japanese_komi_applies_to_white() {
        let score = japanese_score(&split_board(), 5, 2.5, (1, 1), &BTreeSet::new());
        assert_eq!(score.black, 6.0);
        assert_eq!(score.white, 8.5);
        assert_eq!(score.winner, Some(Color::White));
    }

    fn cells_from(size: u8, stones: &[(u8, u8, Color)]) -> Vec<Option<Color>> {
        let mut cells = vec![None; usize::from(size) * usize::from(size)];
        for &(x, y, color) in stones {
            cells[usize::from(y) * usize::from(size) + usize::from(x)] = Some(color);
        }
        cells
    }

    #[test]
    fn suggests_stone_trapped_in_opponent_territory() {
        let mut cells = split_board();
        // x=0 是黑地域；放入一颗白子后，它被黑墙和边界围住且无眼。
        cells[2 * 5] = Some(Color::White);
        let dead = suggested_dead_stones(&cells, 5);
        assert_eq!(dead, BTreeSet::from([p(0, 2)]));
    }

    #[test]
    fn does_not_suggest_walls_in_mutual_standoff() {
        // 两堵墙各自有 10 口气，谁也不能吃掉谁。
        assert!(suggested_dead_stones(&split_board(), 5).is_empty());
    }

    #[test]
    fn does_not_suggest_lone_stone_on_an_open_board() {
        // 空盘对角两颗孤子：空区域一直连到棋盘边缘，不能因对方有一颗子就判死。
        let mut cells = vec![None; 81];
        cells[0] = Some(Color::Black);
        cells[4 * 9 + 4] = Some(Color::White);
        assert!(suggested_dead_stones(&cells, 9).is_empty());
    }

    #[test]
    fn does_not_suggest_seki_groups() {
        // 4×4：黑白各 2 口气且共享同样的两个空点，双方都不能先动手。
        let stones = [
            (0, 0, Color::Black),
            (1, 0, Color::Black),
            (0, 1, Color::Black),
            (0, 2, Color::Black),
            (1, 2, Color::Black),
            (2, 0, Color::White),
            (3, 0, Color::White),
            (3, 1, Color::White),
            (2, 2, Color::White),
            (3, 2, Color::White),
            (0, 3, Color::White),
            (1, 3, Color::White),
            (2, 3, Color::White),
            (3, 3, Color::White),
        ];
        assert!(suggested_dead_stones(&cells_from(4, &stones), 4).is_empty());
    }

    #[test]
    fn suggests_lone_stone_inside_a_large_eye() {
        // 9×9 白棋占满外圈，中央 3×3 留空；中心黑子被白棋包住且白棋气数更多。
        let mut cells = vec![Some(Color::White); 81];
        for y in 3..6u8 {
            for x in 3..6u8 {
                cells[usize::from(y) * 9 + usize::from(x)] = None;
            }
        }
        cells[4 * 9 + 4] = Some(Color::Black);
        let dead = suggested_dead_stones(&cells, 9);
        assert_eq!(dead, BTreeSet::from([p(4, 4)]));
    }

    #[test]
    fn does_not_suggest_group_with_its_own_eye() {
        // 9×9：白棋围住黑环，黑环有一个 3×3 的真眼，白棋在左上角留两口气。
        let mut cells = vec![Some(Color::White); 81];
        for y in 2..=6u8 {
            for x in 2..=6u8 {
                cells[usize::from(y) * 9 + usize::from(x)] = None;
            }
        }
        for y in 2..=6u8 {
            for x in 2..=6u8 {
                if x == 2 || x == 6 || y == 2 || y == 6 {
                    cells[usize::from(y) * 9 + usize::from(x)] = Some(Color::Black);
                }
            }
        }
        cells[0] = None;
        cells[1] = None;
        assert!(suggested_dead_stones(&cells, 9).is_empty());
    }

    #[test]
    fn empty_or_malformed_board_suggests_nothing() {
        assert!(suggested_dead_stones(&[], 0).is_empty());
        assert!(suggested_dead_stones(&[None::<Color>; 16], 5).is_empty());
        assert!(suggested_dead_stones(&[None::<Color>; 25], 5).is_empty());
    }
}
