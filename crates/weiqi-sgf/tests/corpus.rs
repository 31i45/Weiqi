//! SGF corpus 与确定性变异测试（6.5）。
//!
//! 覆盖真实棋谱常见结构：19 路职业风格对局、日本规则、让子、分支与注释、
//! 非方形棋盘、损坏/截断文件。变异测试不依赖外部 fuzz 工具，使用固定种子
//! 对合法 SGF 做删除/插入/替换，要求解析器不 panic、错误可显示。

use weiqi_sgf::{ImportError, parse, parse_tree, write_tree};

const PRO_GAME: &str = "(;FF[4]GM[1]CA[UTF-8]SZ[19]KM[6.5]RU[Japanese]\
DT[2026-11-29]RE[W+2.5]PB[Black]PW[White]\
C[职业风格布局：四角星位与挂角]\
;B[pd];W[dp];B[pp];W[dd];B[fq];W[cn];B[jp];W[qn]\
;B[nc];W[qf];B[nd];W[pf];B[qc];W[nq];B[cf];W[fd]\
;B[bd];W[cc];B[ci];W[fc])";

const HANDICAP_GAME: &str = "(;FF[4]GM[1]SZ[19]HA[4]RU[Japanese]KM[0.5]\
AB[dd][pd][dp][pp]PL[W]\
;C[白棋先走];W[qf];B[nc];W[dc];B[ce];W[qc];B[qe];W[qd];B[pe])";

const BRANCHED_GAME: &str = "(;FF[4]GM[1]SZ[9]C[root]\
;B[ee]C[main];W[ef]\
(;B[de]C[variation-a];W[dd])\
(;B[cc]C[variation-b];W[cd];B[dc]))";

#[test]
fn parses_professional_style_records() {
    let (record, meta) = weiqi_sgf::parse_with_metadata(PRO_GAME).expect("pro game");
    assert_eq!(record.config.size, 19);
    assert!((record.config.komi - 6.5).abs() < f32::EPSILON);
    assert_eq!(record.moves.len(), 20);
    assert_eq!(record.to_move, weiqi_core::Color::Black);
    assert_eq!(meta.result.as_deref(), Some("W+2.5"));
    assert_eq!(meta.black_name.as_deref(), Some("Black"));
    assert_eq!(meta.white_name.as_deref(), Some("White"));

    // 写回再读必须保持手数与规则。
    let out = weiqi_core::sgf::write_with_metadata(&record, &meta);
    let (reparsed, remeta) = weiqi_sgf::parse_with_metadata(&out).expect("round trip");
    assert_eq!(reparsed.moves, record.moves);
    assert_eq!(reparsed.config.ruleset, record.config.ruleset);
    assert_eq!(remeta.result, meta.result);
}

#[test]
fn parses_japanese_handicap_record() {
    let record = parse(HANDICAP_GAME).expect("handicap game");
    assert_eq!(record.config.handicap, 4);
    assert_eq!(record.setup.len(), 4);
    assert_eq!(record.to_move, weiqi_core::Color::White);
    assert_eq!(record.moves.len(), 8);
    assert!((record.config.komi - 0.5).abs() < f32::EPSILON);
}

#[test]
fn parses_branches_and_keeps_comments() {
    let tree = parse_tree(BRANCHED_GAME).expect("branched game");
    assert_eq!(tree.root.comment.as_deref(), Some("root"));
    let first = &tree.root.children[0];
    assert_eq!(first.comment.as_deref(), Some("main"));
    let branch = &first.children[0];
    assert_eq!(branch.children.len(), 2);
    assert_eq!(branch.children[0].comment.as_deref(), Some("variation-a"));
    assert_eq!(branch.children[1].comment.as_deref(), Some("variation-b"));

    let out = write_tree(&tree);
    let reparsed = parse_tree(&out).expect("branch round trip");
    assert_eq!(reparsed, tree);
}

#[test]
fn rejects_non_square_and_corrupt_records_with_actionable_errors() {
    let cases = [
        ("(;FF[4]GM[1]SZ[19:13];B[pd])", "non-square board"),
        ("(;FF[4]GM[1]SZ[abc];B[pd])", "invalid sz"),
        ("(;FF[4]GM[1]SZ[19];B[pd];W[zz])", "outside a 19x19 board"),
        ("(;FF[4]GM[1]SZ[19];W[pd])", "to move"),
        ("(;FF[4]GM[1]SZ[19]RU[NZ];B[pd])", "ruleset"),
        ("(;FF[4]GM[1]SZ[19];B[pd", "syntax"),
        ("(;FF[4]GM[1]SZ[19];B[resign])", "resignation"),
    ];
    for (text, needle) in cases {
        let error: ImportError = parse(text).expect_err(text);
        let message = error.to_string();
        assert!(message.to_lowercase().contains(needle), "{text}: {message}");
    }
}

/// 固定种子的线性同余生成器；避免引入额外依赖。
struct Lcg(u64);

impl Lcg {
    fn next(&mut self) -> u64 {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        self.0
    }

    fn below(&mut self, limit: usize) -> usize {
        if limit == 0 {
            0
        } else {
            (self.next() % limit as u64) as usize
        }
    }
}

#[test]
fn deterministic_mutations_never_panic_and_errors_are_readable() {
    let seeds = [PRO_GAME, HANDICAP_GAME, BRANCHED_GAME];
    let alphabet = b"()[];BWabc123 \\tzZ";

    for seed in seeds {
        let bytes = seed.as_bytes();
        let mut rng = Lcg(0x5eed_1234_abcd_ef01);
        for _ in 0..300 {
            let mut mutated = bytes.to_vec();
            match rng.below(3) {
                0 if !mutated.is_empty() => {
                    let at = rng.below(mutated.len());
                    mutated.remove(at);
                }
                1 => {
                    let at = rng.below(mutated.len() + 1);
                    mutated.insert(at, alphabet[rng.below(alphabet.len())]);
                }
                _ if !mutated.is_empty() => {
                    let at = rng.below(mutated.len());
                    mutated[at] = alphabet[rng.below(alphabet.len())];
                }
                _ => {}
            }
            let text = String::from_utf8_lossy(&mutated);
            if let Err(error) = parse(&text) {
                let message = error.to_string();
                assert!(!message.is_empty(), "empty error for mutation");
                assert!(!message.to_lowercase().contains("panic"), "{message}");
            }
            if let Ok(tree) = parse_tree(&text) {
                let out = write_tree(&tree);
                let _ = parse_tree(&out);
            }
        }
    }
}
