use crate::Color;

/// 最大棋盘点数：SGF 上限 52 路。
const MAX_POINTS: usize = 52 * 52;

/// splitmix64 常量。
const GAMMA: u64 = 0x9E37_79B9_7F4A_7C15;
const MIX_A: u64 = 0xBF58_476D_1CE4_E5B9;
const MIX_B: u64 = 0x94D0_49BB_1331_11EB;

/// 由固定种子确定性生成 (点, 颜色) 的随机表。
const fn build_table() -> [[u64; 2]; MAX_POINTS] {
    let mut table = [[0u64; 2]; MAX_POINTS];
    let mut state: u64 = 0x0BAD_5EED_1234_5678;
    let mut index = 0;
    while index < MAX_POINTS {
        let mut color = 0;
        while color < 2 {
            state = state.wrapping_add(GAMMA);
            let mut z = state;
            z = (z ^ (z >> 30)).wrapping_mul(MIX_A);
            z = (z ^ (z >> 27)).wrapping_mul(MIX_B);
            z ^= z >> 31;
            table[index][color] = if z == 0 { 1 } else { z };
            color += 1;
        }
        index += 1;
    }
    table
}

static ZOBRIST: [[u64; 2]; MAX_POINTS] = build_table();

pub(crate) const fn color_index(color: Color) -> usize {
    match color {
        Color::Black => 0,
        Color::White => 1,
    }
}

/// 单个棋子的哈希值；越界下标返回 0（正常调用不会发生）。
pub(crate) fn stone_hash(index: usize, color: Color) -> u64 {
    ZOBRIST
        .get(index)
        .map_or(0, |entry| entry[color_index(color)])
}

/// 由棋盘内容重新计算 Zobrist 哈希。
pub(crate) fn compute(cells: &[Option<Color>]) -> u64 {
    cells
        .iter()
        .enumerate()
        .fold(0u64, |hash, (index, cell)| match cell {
            Some(color) => hash ^ stone_hash(index, *color),
            None => hash,
        })
}
