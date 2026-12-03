//! GUI 文案表：中文默认、英文完整切换。
//!
//! 所有按钮、字段、对话框与提示的固定文案都集中在这里，避免中英漂移。
//! 专有名词（KataGo、Human SL、SGF、visits）保持原样，不进入本表。

use crate::app::Language;

macro_rules! l10n_table {
    ($($field:ident => ($zh:literal, $en:literal)),* $(,)?) => {
        /// 一组同源的中英文界面文案。
        #[derive(Debug, Clone, Copy, PartialEq, Eq)]
        pub struct L10n {
            $(pub $field: &'static str,)*
        }

        impl L10n {
            const ZH: Self = Self { $($field: $zh,)* };
            const EN: Self = Self { $($field: $en,)* };
        }

        static ZH_L10N: L10n = L10n::ZH;
        static EN_L10N: L10n = L10n::EN;

        /// 全部条目的 `(中文, English)` 对照；用于保证两种语言都非空且不同。
        #[cfg(test)]
        pub(crate) const ALL_LABELS: &[(&str, &str)] = &[$(($zh, $en),)*];
    };
}

l10n_table! {
    // 通用
    window_title => ("围棋 · 本地人机", "Weiqi · Local vs AI"),
    quit => ("退出", "Quit"),
    confirm => ("确认", "Confirm"),
    cancel => ("取消", "Cancel"),

    // 设置页 / 继续卡片
    setup_intro => (
        "选择对手档位与规则，然后点「开始对局」或按 Enter。",
        "Choose an opponent and rules, then start the game (or press Enter)."
    ),
    start_game => ("开始对局", "Start game"),
    setup_header_title => ("开始对局", "New game"),
    game_header_title => ("对局", "Game"),
    recheck_engines => ("重新检查引擎", "Recheck engines"),
    previous_game => ("上一局存档", "Previous game"),
    resume => ("继续上一局", "Resume"),
    resume_error_prefix => ("无法继续上一局：", "Cannot resume the previous game: "),
    resume_error_suffix => (
        "。可开始新对局；自动存档文件已保留。",
        ". Start a new game; the autosave file was kept."
    ),
    board => ("棋盘", "Board"),
    moves => ("手数", "Moves"),
    show_move_numbers => ("显示手数", "Move numbers"),
    opponent => ("对手", "Opponent"),
    saved_at => ("保存时间", "Saved at"),
    hotseat => ("热座", "Hotseat"),
    mode => ("模式", "Mode"),
    hotseat_mode => ("热座（双人同屏）", "Hotseat (two players)"),
    black_side => ("执黑", "Black"),
    white_side => ("执白", "White"),

    // 档位筛选
    filter => ("筛选", "Filter"),
    filter_hint => ("如 15k / 5d / k / d", "e.g. 15k / 5d / k / d"),
    all => ("全部", "All"),
    all_lower => ("全部", "all"),
    kyu => ("级位 (k)", "Kyu (k)"),
    dan => ("段位 (d)", "Dan (d)"),
    current_filter => ("当前筛选", "Filter"),
    profiles => ("档位", "opponents"),
    change_opponent => ("换对手…", "Change opponent..."),
    change_opponent_hint => (
        "当前局面保留，只更换对手与难度",
        "Keep the current position; only the opponent changes"
    ),
    switching_opponent => ("正在准备新对手…", "Preparing new opponent..."),
    current => ("当前", "current"),
    shortcuts_link => ("快捷键与玩法 ?", "Shortcuts & help ?"),
    rank_estimate_hint => (
        "段位为估算难度，用于挑选对手，不代表正式棋力",
        "Rank is estimated difficulty for choosing an opponent, not an official rating"
    ),
    invalid_filter => ("无效筛选，已显示全部档位", "Invalid filter; showing all opponents"),
    no_profiles => ("没有匹配的档位。", "No opponents match."),
    no_profiles_for => ("没有匹配的档位：", "No opponents match"),
    clear_filter => ("清除筛选", "Clear filter"),
    available => ("可用", "Available"),
    needs_engine => ("需要引擎", "Needs engine"),
    needs_model => ("需要模型", "Needs model"),

    // 对局设置
    game_settings => ("对局设置", "Game settings"),
    settings_hint => (
        "开始对局或切换语言/主题时会写入 settings.json。",
        "Saved to settings.json when the game starts or language/theme changes."
    ),
    board_size => ("棋盘尺寸", "Board size"),
    rules => ("规则", "Rules"),
    chinese_rules => ("中国 (7.5)", "Chinese (7.5)"),
    japanese_rules => ("日本 (6.5)", "Japanese (6.5)"),
    rule_chinese => ("中国", "Chinese"),
    rule_japanese => ("日本", "Japanese"),
    komi => ("贴目", "Komi"),
    handicap => ("让子", "Handicap"),
    playing_side => ("执子", "Play as"),
    time_control => ("时间制", "Time control"),
    main_time => ("主时限", "Main time"),
    byoyomi_period => ("读秒时长", "Byoyomi period"),
    byoyomi_periods => ("读秒次数", "Byoyomi periods"),
    increment => ("每手加秒", "Increment"),
    period_time => ("每周期时长", "Period time"),
    stones_per_period => ("每周期手数", "Stones per period"),
    language => ("语言", "Language"),
    coordinates => ("坐标", "Coordinates"),
    show_coordinates => ("显示坐标", "Show coordinates"),
    sound => ("音效", "Sound"),
    sound_enable => ("落子音效", "Stone sounds"),
    ai_thinking => ("AI 思考中", "AI thinking"),
    theme => ("主题", "Theme"),
    theme_default => ("默认", "Default"),
    theme_high_contrast => ("高对比", "High contrast"),
    theme_no_color => ("无色", "No color"),
    no_opponent => ("未选择", "none"),
    engines => ("引擎", "Engines"),
    unavailable => ("不可用", "Unavailable"),

    // 时间制名称
    time_unlimited => ("不限时", "Unlimited"),
    time_absolute => ("绝对限时", "Absolute"),
    time_byoyomi => ("读秒", "Byoyomi"),
    time_fischer => ("Fischer 加秒", "Fischer"),
    time_canadian => ("加拿大制", "Canadian"),

    // 对局工具栏
    pass_button => ("停一手 (P)", "Pass (P)"),
    pause_button => ("暂停 (空格)", "Pause (Space)"),
    unpause_button => ("继续 (空格)", "Resume (Space)"),
    resign_button => ("认输 (R)", "Resign (R)"),
    undo_button => ("悔棋 (U)", "Undo (U)"),
    new_game_button => ("新局 (N)", "New game (N)"),
    save_button => ("保存 (S)", "Save (S)"),
    hint_button => ("提示 (H)", "Hint (H)"),
    high_contrast_toggle => ("高对比", "High contrast"),

    // 实时胜率
    live_winrate => ("实时胜率", "Live winrate"),
    live_winrate_pending => ("分析中…", "Analyzing..."),
    live_winrate_unavailable => (
        "需要 KataGo 等外部分析引擎",
        "needs an external analysis engine such as KataGo"
    ),
    live_winrate_no_result => ("暂无胜率", "no estimate yet"),
    winrate_black => ("黑", "Black"),
    winrate_white => ("白", "White"),
    winrate_leads => ("领先", "leads by"),
    winrate_points => ("目", "points"),
    winrate_even => ("均势", "even"),
    winrate_quick_note => ("快速估算 · 60 visits", "quick estimate · 60 visits"),
    ai_suggestions => ("AI 建议", "AI suggestions"),
    ai_suggestions_hint => (
        "点击按建议落子；百分比为黑方胜率",
        "click to play; percentages are Black's winrate"
    ),

    // 计分 / 结果
    agree_button => ("同意结果 (Enter)", "Agree (Enter)"),
    resume_button => ("继续对弈 (Esc)", "Resume (Esc)"),
    suggest_dead_button => ("建议死子", "Suggest dead stones"),
    clear_dead_button => ("清除死子", "Clear dead stones"),
    suggest_dead_pending => ("正在分析死子…", "Analyzing dead stones..."),
    suggest_dead_hint => ("优先用 KataGo；无引擎时本地保守检查（结果可手动修正）", "uses KataGo when available; otherwise a conservative local check (editable)"),
    play_again_button => ("再来一局 (N)", "New game (N)"),
    save_sgf_button => ("保存棋谱 (S)", "Save SGF (S)"),
    review_button => ("复盘 (R)", "Review (R)"),
    review_quality_button => ("复盘并分析", "Review + analyze"),
    review_quality_tip => (
        "打开复盘并自动整局扫描，完成后显示准确率、问题手与错误分布",
        "Open review and analyze the whole game for accuracy, top issues, and issue breakdown"
    ),
    review_value_hint => (
        "复盘可看胜率曲线、失误排名与错题重练",
        "Review shows the win-rate curve, biggest mistakes, and mistake practice"
    ),
    review_variation_hint => (
        "右键或 Shift+点击棋盘：在当前手试下变化",
        "Right-click or Shift+click the board: try a variation"
    ),
    rank_help_button => ("等级说明", "About ranks"),
    rank_help_title => ("等级与校准", "Ranks and calibration"),
    new_game_settings_button => ("新对局设置", "New game settings"),
    quit_button => ("退出 (Q)", "Quit (Q)"),
    confirm_button => ("确认 (Enter)", "Confirm (Enter)"),
    cancel_button => ("取消 (Esc)", "Cancel (Esc)"),

    // 棋谱库
    gallery_button => ("棋谱库", "Game library"),
    record_button => ("战绩", "Record"),
    record_title => ("本机战绩", "Local record"),
    record_empty => ("还没有对局记录", "No games recorded yet"),
    record_empty_hint => ("完成一局人机对局或复盘后，这里会显示战绩、准确率与错题统计。", "Finish a game against the AI or review one to see results, accuracy and practice stats here."),
    record_totals => ("总计", "Totals"),
    record_games => ("局", "games"),
    record_wins => ("胜", "wins"),
    record_losses => ("负", "losses"),
    record_draws => ("平", "draws"),
    // 英文在数量为 1 时改用单数；中文两种形式相同。
    record_game_one => ("局", "game"),
    record_win_one => ("胜", "win"),
    record_loss_one => ("负", "loss"),
    record_draw_one => ("平", "draw"),
    record_winrate => ("胜率", "win rate"),
    record_last => ("最近一局", "last played"),
    record_by_opponent => ("按对手", "by opponent"),
    record_col_opponent => ("对手", "Opponent"),
    record_col_games => ("对局", "Games"),
    record_review => ("复盘", "review"),
    record_moves => ("手", "moves"),
    record_move_one => ("手", "move"),
    record_accuracy => ("平均准确率", "average accuracy"),
    record_practice => ("错题重练", "practice"),
    record_corrected => ("改对", "corrected"),
    record_errors => ("错误类型", "error types"),
    gallery_title => ("棋谱库", "Game library"),
    gallery_empty => ("还没有归档棋谱。", "No archived games yet."),
    gallery_empty_hint => (
        "对局结束后会自动保存到这里，也可以直接打开 SGF 文件。",
        "Finished games are saved here automatically; you can also open an SGF file."
    ),
    gallery_no_match => ("没有匹配的棋谱。", "No games match the search."),
    gallery_search_hint => ("搜索对手 / 日期 / 结果", "Search opponent / date / result"),
    gallery_sort_newest => ("最新优先", "Newest first"),
    gallery_sort_oldest => ("最早优先", "Oldest first"),
    gallery_sort_most_moves => ("手数从多到少", "Most moves first"),
    gallery_sort_fewest_moves => ("手数从少到多", "Fewest moves first"),
    gallery_open_sgf => ("打开 SGF…", "Open SGF..."),
    gallery_review => ("复盘", "Review"),
    gallery_back => ("返回设置", "Back to setup"),
    gallery_refresh => ("刷新", "Refresh"),
    gallery_delete => ("删除", "Delete"),
    gallery_delete_question => (
        "删除这份归档棋谱？文件会从棋谱库目录移除，无法恢复。",
        "Delete this archived game? The file is removed from the library folder and cannot be restored."
    ),
    gallery_deleted => ("已删除", "deleted"),
    gallery_delete_failed => ("删除失败", "delete failed"),
    gallery_unreadable_one => ("个棋谱无法读取", "archived game could not be read"),
    gallery_unreadable_many => ("个棋谱无法读取", "archived games could not be read"),
    result_black => ("黑方", "Black"),
    result_white => ("白方", "White"),
    result_draw => ("和棋", "Draw"),
    result_resign => ("中盘胜", "wins by resignation"),
    result_timeout => ("超时胜", "wins on time"),
    result_forfeit => ("胜（对手违规）", "wins by forfeit"),
    result_points => ("胜", "wins by"),
    result_points_unit => ("目", "points"),

    // 复盘
    review_back => ("退出复盘", "Exit review"),
    review_first => ("开局", "Start"),
    review_prev => ("上一手", "Previous"),
    review_next => ("下一手", "Next"),
    review_last => ("末手", "End"),
    review_play => ("自动播放 (Space)", "Auto play (Space)"),
    review_pause => ("暂停播放 (Space)", "Pause (Space)"),
    // 800×600 的固定操作条只有约 250 pt 宽，带快捷键提示的标签会多换一行，
    // 把分析卡挤出首屏；紧凑窗口用不带提示的短标签，快捷键在帮助里。
    review_play_short => ("自动播放", "Auto play"),
    review_pause_short => ("暂停", "Pause"),
    review_variations => ("同位置变化", "Variations"),
    review_key_moves => ("重点手", "Key moves"),
    review_branch_points => ("分支手", "Branch points"),
    review_jump_move => ("跳转到该手", "Jump to this move"),
    review_blunder => ("最大失误 (B)", "Biggest loss (B)"),
    review_delete => ("删除变化 (Del)", "Delete (Del)"),
    review_undo_delete => ("撤销删除 (U)", "Undo delete (U)"),
    review_comment => ("注释", "Comment"),
    review_comment_clear => ("清空", "Clear"),
    review_ownership => ("归属 (O)", "Ownership (O)"),
    review_view_black => ("视角 黑", "View Black"),
    review_view_white => ("视角 白", "View White"),
    review_view_tip => (
        "切换分析视角 (V)：胜率、目差与候选按黑方或白方显示",
        "switch analysis viewpoint (V): winrate, score and candidates follow Black or White"
    ),
    review_coach => ("教练 (E)", "Coach (E)"),
    review_depth => ("分析强度", "Analysis depth"),
    review_depth_quick => ("快 · 1s", "Quick · 1s"),
    review_depth_standard => ("标准 · 3s", "Standard · 3s"),
    review_depth_deep => ("深 · 8s", "Deep · 8s"),
    review_deep_scan => ("深扫", "Deep scan"),
    review_deep_scan_tip => (
        "按当前分析强度重扫整局，可随时停止",
        "re-analyze the whole game at the current strength; stop anytime"
    ),
    review_deep_scan_stop => ("停止", "Stop"),
    review_continue => ("从这手续弈", "Play on"),
    review_promote => ("设为主线", "Set main"),
    review_promote_tip => (
        "把当前变化设为棋谱主线；当前局面与分析不变",
        "make the current variation the main line; position and analysis stay"
    ),
    review_promote_done => ("当前已是主线", "already the main line"),
    review_marks => ("标记", "Marks"),
    review_mark_label => ("文", "A"),
    review_mark_triangle_tip => (
        "点击棋盘放置/切换三角，右键清除",
        "click the board to toggle a triangle; right-click clears"
    ),
    review_mark_square_tip => (
        "点击棋盘放置/切换方块，右键清除",
        "click the board to toggle a square; right-click clears"
    ),
    review_mark_circle_tip => (
        "点击棋盘放置/切换圆，右键清除",
        "click the board to toggle a circle; right-click clears"
    ),
    review_mark_cross_tip => (
        "点击棋盘放置/切换叉，右键清除",
        "click the board to toggle a cross; right-click clears"
    ),
    review_mark_label_tip => (
        "先在下方输入文字，再点击棋盘放置标签",
        "type a label below, then click the board to place it"
    ),
    review_mark_label_hint => ("标签文字，如 A、1、劫", "label text, e.g. A, 1, ko"),
    review_mark_hint => (
        "标记模式：左键添加/切换，右键清除，Esc 退出",
        "mark mode: click to toggle, right-click to clear, Esc to exit"
    ),
    review_continue_tip => (
        "以当前局面开始一局不限时的本地人机对弈",
        "start an untimed local game from this position"
    ),
    review_continue_finished => ("当前局面已结束，不能继续对弈", "this position is finished"),
    review_continue_empty => ("空棋盘无需续弈，请先前进到有棋子的局面", "empty board: advance to a position with stones first"),
    review_continue_title => ("从当前局面继续对弈？", "Continue from this position?"),
    review_continue_start => ("开始对弈", "Start game"),
    review_practice => ("错题重练 (P)", "Practice (P)"),
    review_coordinates => ("坐标 (T)", "Coordinates (T)"),
    review_save => ("保存 (S)", "Save (S)"),
    review_move_count => ("手数", "Move"),
    review_winrate => ("黑方胜率", "Black winrate"),
    review_winrate_tab => ("胜率", "Winrate"),
    review_score => ("黑方目差（正黑负白）", "Black score (plus = Black)"),
    review_score_tab => ("目差", "Score"),
    review_winrate_empty => ("胜率数据尚未就绪…", "winrate data not ready..."),
    review_score_empty => ("目差数据尚未就绪…", "score data not ready..."),
    review_heuristic_tab => ("启发分（纯 Rust）", "Heuristic score (pure Rust)"),
    review_analysis_pending => ("正在准备分析引擎…", "Preparing analysis engine..."),
    review_close_title => ("退出复盘？", "Exit review?"),
    review_close_body => (
        "未保存的变化（分支与注释）将丢失。",
        "Unsaved variations and comments will be lost."
    ),
    review_save_exit => ("保存并退出", "Save and exit"),
    review_exit => ("直接退出", "Exit without saving"),
    review_cancel => ("继续复盘", "Keep reviewing"),

    // 引擎不可用对话框
    health_title => ("对手需要引擎", "Opponent needs an engine"),
    engine_setup_title => ("引擎管理", "Engine manager"),
    needs_engine_sentence => (
        "需要外部引擎，但当前不可用。",
        "needs an external engine, but none is available."
    ),
    use_pure_rust => ("改用纯 Rust", "Use pure Rust"),
    fallback_prefix => ("可改用纯 Rust 档位", "You can use pure-Rust"),

    // 引擎管理
    engine_manager_button => ("引擎…", "Engines…"),
    engine_close => ("关闭", "Close"),
    engine_row_import => ("导入引擎…", "Import engine..."),
    engine_banner => (
        "部分档位需要外部引擎",
        "Some opponents need an external engine"
    ),
    engine_manager_intro => (
        "随包引擎自动发现并校验；自定义引擎写入 engines.json。导入会校验每个文件并握手试走。",
        "Bundled engines are discovered and verified automatically; custom engines live in engines.json. Import verifies every file and runs a handshake test."
    ),
    engine_scanning => ("正在检查引擎…", "Scanning engines..."),
    engine_verifying => ("正在校验文件…", "Verifying files..."),
    engine_import_running => ("正在握手测试…", "Testing engine handshake..."),
    engine_scan_placeholder => ("正在读取引擎配置…", "Reading engine configuration..."),
    engine_bundled => ("随包", "Bundled"),
    engine_custom => ("自定义", "Custom"),
    engine_disabled => ("已停用", "Disabled"),
    engine_enable => ("启用", "Enable"),
    engine_disable => ("停用", "Disable"),
    engine_remove => ("移除", "Remove"),
    engine_import => ("导入引擎包…", "Import engine package..."),
    engine_import_confirm => ("导入并测试", "Import and test"),
    engine_import_duplicate => (
        "同名引擎已存在，请先移除后再导入。",
        "An engine with this name already exists; remove it before importing."
    ),
    engine_import_note => (
        "导入前会在后台启动引擎并试走一手；文件保持原位置，不会复制或删除。",
        "Before import, the engine is started and asked for one move; files stay in place and are neither copied nor deleted."
    ),
    engine_verify_title => ("校验引擎包", "Verify engine package"),
    engine_license => ("许可", "License"),
    engine_source => ("来源", "Source"),
    engine_notices => ("第三方声明", "Notices"),
    engine_files => ("文件", "Files"),
    engine_package_size => ("包大小", "Package size"),
    engine_verified => (
        "✓ 全部文件 SHA-256 校验通过",
        "✓ All files passed SHA-256 verification"
    ),
    engine_sha256 => ("SHA-256 指纹", "SHA-256 digest"),
    engine_no_engines => (
        "尚未发现外部引擎。30k–10k 由纯 Rust 提供，仍可正常对局；完整安装包已随附 KataGo。",
        "No external engines found. Pure Rust covers 30k–10k, so you can still play; the full package already includes KataGo."
    ),
    engine_bundled_note => (
        "随包引擎由安装包清单校验，只能查看，不能在此修改。",
        "Bundled engines are verified by the package manifest and are read-only here."
    ),
    engine_official => ("KataGo 官方发布", "KataGo releases"),
    engine_networks => ("神经网络", "Networks"),
    engine_no_autodownload => (
        "本应用不会自动下载引擎或模型；需要更强模型时请从官方来源获取，再用「导入引擎包」导入。",
        "This app never downloads engines or models automatically; get stronger models from official sources, then use \"Import engine package\"."
    ),
    engine_remove_title => ("移除引擎？", "Remove engine?"),
    engine_remove_body => (
        "只从 engines.json 删除记录，磁盘上的文件不会被删除。",
        "Only the engines.json record is removed; files on disk are left untouched."
    ),
    engine_remove_confirm => ("移除记录", "Remove record"),

    // 提示与错误
    save_cancelled => ("已取消保存", "save cancelled"),
    error_hint => (
        "请检查棋盘、贴目与让子设置后重试。",
        "Check the board size, komi and handicap and try again."
    ),
    no_cjk_font => (
        "未找到中文字体，已切换 English",
        "No Chinese font found; switched to English."
    ),
}

/// 取得对应语言的文案表。
#[must_use]
pub const fn labels(lang: Language) -> &'static L10n {
    match lang {
        Language::Zh => &ZH_L10N,
        Language::En => &EN_L10N,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chinese_is_the_default_language() {
        assert_eq!(Language::default(), Language::Zh);
        assert_eq!(Language::Zh.window_title(), "围棋 · 本地人机");
        assert_eq!(Language::En.window_title(), "Weiqi · Local vs AI");
    }

    fn has_cjk(text: &str) -> bool {
        text.chars()
            .any(|ch| ('\u{4e00}'..='\u{9fff}').contains(&ch))
    }

    #[test]
    fn every_label_is_present_in_both_languages_and_differs() {
        for (zh, en) in ALL_LABELS {
            assert!(!zh.trim().is_empty(), "中文文案为空");
            assert!(!en.trim().is_empty(), "English label is empty");
            assert_ne!(zh, en, "中英文文案不应相同：{zh}");
            assert!(!has_cjk(en), "英文文案不得残留中文：{en}");
        }
    }

    #[test]
    fn button_labels_map_to_their_language() {
        let zh = labels(Language::Zh);
        let en = labels(Language::En);
        assert_eq!(zh.start_game, "开始对局");
        assert_eq!(en.start_game, "Start game");
        assert_eq!(zh.confirm_button, "确认 (Enter)");
        assert_eq!(en.confirm_button, "Confirm (Enter)");
        assert_eq!(zh.pass_button, "停一手 (P)");
        assert_eq!(en.pass_button, "Pass (P)");
        assert_eq!(zh.resume, "继续上一局");
        assert_eq!(en.resume, "Resume");
        assert!(en.recheck_engines.contains("Recheck"));
    }
}
