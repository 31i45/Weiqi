//! 协议 serde 往返与 wire 格式固化测试（v3）。

use weiqi_protocol::{
    CapturesDto, ClientMessage, ClockStateDto, EndReasonDto, ErrorCode, GameConfigDto,
    GameResultDto, MAX_DISPLAY_NAME_CHARS, MIN_SUPPORTED_VERSION, PROTOCOL_VERSION, PlayerClockDto,
    Ruleset, ServerMessage, StateDto, TimeControlDto, WireColor, WireMove, is_compatible,
    max_moves_for_size, negotiate_version, sanitize_display_name,
};

/// 构造一份默认（不限时）的时钟状态。
fn unlimited_clocks(to_move: WireColor) -> ClockStateDto {
    let player = PlayerClockDto {
        main_left_secs: 0,
        byoyomi_left_secs: 0,
        periods_left: 0,
        in_byoyomi: false,
    };
    ClockStateDto {
        black: player,
        white: player,
        to_move,
        unlimited: true,
    }
}

/// 构造一份非零时间制的时钟状态。
fn timed_clocks(to_move: WireColor) -> ClockStateDto {
    ClockStateDto {
        black: PlayerClockDto {
            main_left_secs: 412,
            byoyomi_left_secs: 0,
            periods_left: 3,
            in_byoyomi: false,
        },
        white: PlayerClockDto {
            main_left_secs: 0,
            byoyomi_left_secs: 27,
            periods_left: 2,
            in_byoyomi: true,
        },
        to_move,
        unlimited: false,
    }
}

fn state_dto(seq: u64, last_move: Option<WireMove>, to_move: WireColor) -> StateDto {
    StateDto {
        seq,
        mov_number: u32::try_from(seq).unwrap_or(u32::MAX),
        to_move,
        last_move,
        captures: CapturesDto { black: 0, white: 0 },
        clocks: unlimited_clocks(to_move),
    }
}

fn roundtrip_client(msg: &ClientMessage) {
    let json = serde_json::to_string(msg).expect("客户端消息序列化失败");
    let back: ClientMessage = serde_json::from_str(&json).expect("客户端消息反序列化失败");
    assert_eq!(&back, msg, "客户端消息往返不一致: {json}");
}

fn roundtrip_server(msg: &ServerMessage) {
    let json = serde_json::to_string(msg).expect("服务端消息序列化失败");
    let back: ServerMessage = serde_json::from_str(&json).expect("服务端消息反序列化失败");
    assert_eq!(&back, msg, "服务端消息往返不一致: {json}");
}

#[test]
fn client_messages_roundtrip() {
    let cases = [
        ClientMessage::Hello {
            min_version: MIN_SUPPORTED_VERSION,
            max_version: PROTOCOL_VERSION,
            public_key: "BASE64_PUBLIC_KEY".to_string(),
            machine_code_hash: "abc123".to_string(),
            display_name: "player-1".to_string(),
            client_name: "weiqi".to_string(),
            client_version: "0.1.0".to_string(),
            capabilities: vec![String::from("resume"), String::from("history")],
        },
        ClientMessage::AuthResponse {
            signature: "BASE64_SIGNATURE".to_string(),
        },
        ClientMessage::QueueJoin {
            board_size: 19,
            ruleset: Ruleset::Chinese,
            komi: 7.5,
            time_control: TimeControlDto::default(),
        },
        ClientMessage::QueueJoin {
            board_size: 9,
            ruleset: Ruleset::Chinese,
            komi: 6.5,
            time_control: TimeControlDto {
                main_secs: 600,
                byoyomi_secs: 30,
                periods: 3,
            },
        },
        ClientMessage::LeaveQueue,
        ClientMessage::Play {
            game_id: "g1".to_string(),
            seq: 0,
            mov: WireMove::Play { x: 3, y: 4 },
        },
        ClientMessage::Play {
            game_id: "g1".to_string(),
            seq: 1,
            mov: WireMove::Pass,
        },
        ClientMessage::Play {
            game_id: "g1".to_string(),
            seq: 2,
            mov: WireMove::Resign,
        },
        ClientMessage::Resume {
            game_id: "g1".to_string(),
            resume_token: "token".to_string(),
            last_seq: 7,
        },
        ClientMessage::Ping {
            nonce: "n-1".to_string(),
        },
    ];

    for msg in &cases {
        roundtrip_client(msg);
    }
}

#[test]
fn server_messages_roundtrip() {
    let timed_config = GameConfigDto {
        board_size: 19,
        komi: 7.5,
        ruleset: Ruleset::Chinese,
        time_control: TimeControlDto {
            main_secs: 600,
            byoyomi_secs: 30,
            periods: 3,
        },
    };

    let cases = [
        ServerMessage::HelloAck {
            version: PROTOCOL_VERSION,
            server_time_ms: 1_795_843_200_000,
            challenge_nonce: "nonce-xyz".to_string(),
            capabilities: vec![String::from("resume"), String::from("history")],
        },
        ServerMessage::MatchFound {
            game_id: "g1".to_string(),
            opponent: "player-2".to_string(),
        },
        ServerMessage::GameStart {
            game_id: "g1".to_string(),
            config: GameConfigDto::new(19, 7.5),
            your_color: WireColor::Black,
            moves: Vec::new(),
            state: state_dto(0, None, WireColor::Black),
            resume_token: Some(String::from("token-a")),
        },
        ServerMessage::GameStart {
            game_id: "g2".to_string(),
            config: timed_config,
            your_color: WireColor::White,
            moves: vec![
                WireMove::Play { x: 3, y: 4 },
                WireMove::Play { x: 15, y: 15 },
            ],
            state: state_dto(2, Some(WireMove::Play { x: 15, y: 15 }), WireColor::Black),
            resume_token: None,
        },
        ServerMessage::State {
            game_id: "g1".to_string(),
            seq: 2,
            mov_number: 2,
            to_move: WireColor::White,
            last_move: Some(WireMove::Play { x: 3, y: 4 }),
            captures: CapturesDto { black: 1, white: 2 },
            clocks: timed_clocks(WireColor::White),
        },
        ServerMessage::State {
            game_id: "g1".to_string(),
            seq: 3,
            mov_number: 3,
            to_move: WireColor::Black,
            last_move: Some(WireMove::Pass),
            captures: CapturesDto { black: 1, white: 2 },
            clocks: timed_clocks(WireColor::Black),
        },
        ServerMessage::Clock {
            game_id: "g1".to_string(),
            seq: 3,
            clocks: timed_clocks(WireColor::White),
        },
        ServerMessage::MoveAccepted {
            game_id: "g1".to_string(),
            seq: 7,
        },
        ServerMessage::Resumed {
            game_id: "g1".to_string(),
            config: GameConfigDto::new(19, 7.5),
            your_color: WireColor::Black,
            moves: vec![WireMove::Play { x: 3, y: 4 }],
            state: state_dto(1, Some(WireMove::Play { x: 3, y: 4 }), WireColor::White),
            resume_token: Some(String::from("token-b")),
        },
        ServerMessage::GameOver {
            game_id: "g1".to_string(),
            seq: 4,
            result: GameResultDto {
                winner: Some(WireColor::White),
                reason: EndReasonDto::DoublePass,
                black_score: 180.0,
                white_score: 188.5,
            },
        },
        ServerMessage::Error {
            code: ErrorCode::IllegalMove,
            message: "illegal move".to_string(),
            game_id: Some(String::from("g1")),
            request_id: None,
        },
        ServerMessage::Error {
            code: ErrorCode::VersionMismatch,
            message: "unsupported version".to_string(),
            game_id: None,
            request_id: Some(String::from("req-1")),
        },
        ServerMessage::Pong {
            nonce: "n-1".to_string(),
        },
    ];

    for msg in &cases {
        roundtrip_server(msg);
    }
}

#[test]
fn wire_move_variants_roundtrip() {
    for mov in [
        WireMove::Play { x: 0, y: 18 },
        WireMove::Pass,
        WireMove::Resign,
    ] {
        let json = serde_json::to_string(&mov).expect("WireMove 序列化失败");
        let back: WireMove = serde_json::from_str(&json).expect("WireMove 反序列化失败");
        assert_eq!(back, mov);
    }
}

#[test]
fn wire_format_is_stable() {
    let hello = ClientMessage::Hello {
        min_version: 3,
        max_version: 3,
        public_key: "pk".to_string(),
        machine_code_hash: "mch".to_string(),
        display_name: "Alice".to_string(),
        client_name: "weiqi".to_string(),
        client_version: "0.1.0".to_string(),
        capabilities: vec![String::from("resume")],
    };
    assert_eq!(
        serde_json::to_string(&hello).unwrap(),
        r#"{"type":"hello","min_version":3,"max_version":3,"public_key":"pk","machine_code_hash":"mch","display_name":"Alice","client_name":"weiqi","client_version":"0.1.0","capabilities":["resume"]}"#
    );

    let play = ClientMessage::Play {
        game_id: "g1".to_string(),
        seq: 0,
        mov: WireMove::Play { x: 3, y: 4 },
    };
    assert_eq!(
        serde_json::to_string(&play).unwrap(),
        r#"{"type":"play","game_id":"g1","seq":0,"mov":{"type":"play","x":3,"y":4}}"#
    );

    assert_eq!(
        serde_json::to_string(&WireColor::Black).unwrap(),
        r#""black""#
    );
    assert_eq!(
        serde_json::to_string(&WireColor::White).unwrap(),
        r#""white""#
    );
    assert_eq!(
        serde_json::to_string(&Ruleset::Chinese).unwrap(),
        r#""chinese""#
    );
    assert_eq!(
        serde_json::to_string(&WireMove::Pass).unwrap(),
        r#"{"type":"pass"}"#
    );
    assert_eq!(
        serde_json::to_string(&WireMove::Resign).unwrap(),
        r#"{"type":"resign"}"#
    );
    assert_eq!(
        serde_json::to_string(&EndReasonDto::DoublePass).unwrap(),
        r#""double_pass""#
    );
    assert_eq!(
        serde_json::to_string(&EndReasonDto::Resign).unwrap(),
        r#""resign""#
    );
    assert_eq!(
        serde_json::to_string(&EndReasonDto::Timeout).unwrap(),
        r#""timeout""#
    );
    assert_eq!(
        serde_json::to_string(&ErrorCode::GameNotFound).unwrap(),
        r#""game_not_found""#
    );
    assert_eq!(
        serde_json::to_string(&ServerMessage::Pong {
            nonce: String::from("n-1"),
        })
        .unwrap(),
        r#"{"type":"pong","nonce":"n-1"}"#
    );
    assert_eq!(
        serde_json::to_string(&ClientMessage::Ping {
            nonce: String::from("n-1"),
        })
        .unwrap(),
        r#"{"type":"ping","nonce":"n-1"}"#
    );
    assert_eq!(
        serde_json::to_string(&ClientMessage::LeaveQueue).unwrap(),
        r#"{"type":"leave_queue"}"#
    );
}

#[test]
fn state_omits_stones_and_carries_seq() {
    let state = ServerMessage::State {
        game_id: "g1".to_string(),
        seq: 42,
        mov_number: 42,
        to_move: WireColor::White,
        last_move: Some(WireMove::Play { x: 3, y: 4 }),
        captures: CapturesDto { black: 1, white: 0 },
        clocks: timed_clocks(WireColor::White),
    };
    let json = serde_json::to_string(&state).unwrap();
    assert!(!json.contains("stones"), "v3 state 不得携带 stones: {json}");
    for key in [
        r#""type":"state""#,
        r#""game_id":"g1""#,
        r#""seq":42"#,
        r#""mov_number":42"#,
        r#""to_move""#,
        r#""last_move""#,
        r#""captures""#,
        r#""clocks""#,
    ] {
        assert!(json.contains(key), "缺少字段 {key}: {json}");
    }
}

#[test]
fn optional_fields_are_omitted_when_none() {
    let start = ServerMessage::GameStart {
        game_id: "g1".to_string(),
        config: GameConfigDto::new(9, 7.5),
        your_color: WireColor::Black,
        moves: Vec::new(),
        state: state_dto(0, None, WireColor::Black),
        resume_token: None,
    };
    let json = serde_json::to_string(&start).unwrap();
    assert!(
        !json.contains("resume_token"),
        "None 令牌不应出现在线路上: {json}"
    );

    let error = ServerMessage::Error {
        code: ErrorCode::Busy,
        message: String::from("busy"),
        game_id: None,
        request_id: None,
    };
    let json = serde_json::to_string(&error).unwrap();
    assert!(!json.contains("game_id"), "{json}");
    assert!(!json.contains("request_id"), "{json}");
}

#[test]
fn version_negotiation() {
    assert_eq!(PROTOCOL_VERSION, 3);
    assert_eq!(MIN_SUPPORTED_VERSION, 3);
    assert!(is_compatible(PROTOCOL_VERSION));
    assert!(!is_compatible(0));
    assert!(!is_compatible(2));
    assert!(!is_compatible(PROTOCOL_VERSION + 1));

    assert_eq!(negotiate_version(3, 3), Some(3));
    assert_eq!(negotiate_version(2, 5), Some(3));
    assert_eq!(negotiate_version(4, 5), None);
    assert_eq!(negotiate_version(1, 2), None);
    assert_eq!(negotiate_version(5, 3), None);
}

#[test]
fn limits_are_sane() {
    assert_eq!(max_moves_for_size(9), 162);
    assert_eq!(max_moves_for_size(19), 722);
    assert_eq!(
        sanitize_display_name("a\u{7}b\nc"),
        String::from("abc"),
        "控制字符必须移除"
    );
    let long = "x".repeat(MAX_DISPLAY_NAME_CHARS + 10);
    assert_eq!(
        sanitize_display_name(&long).chars().count(),
        MAX_DISPLAY_NAME_CHARS
    );
}

#[test]
fn game_config_default() {
    let config = GameConfigDto::default();
    assert_eq!(config.board_size, 19);
    assert_eq!(config.komi, 7.5);
    assert_eq!(config.ruleset, Ruleset::Chinese);
    assert_eq!(config.time_control, TimeControlDto::unlimited());

    let custom = GameConfigDto::new(9, 6.5);
    assert_eq!(custom.board_size, 9);
    assert_eq!(custom.komi, 6.5);
    assert_eq!(custom.ruleset, Ruleset::Chinese);
    assert_eq!(custom.time_control, TimeControlDto::unlimited());
}

#[test]
fn wire_move_as_point() {
    assert_eq!(WireMove::Play { x: 3, y: 4 }.as_point(), Some((3, 4)));
    assert_eq!(WireMove::Pass.as_point(), None);
    assert_eq!(WireMove::Resign.as_point(), None);
}

#[test]
fn error_code_display() {
    assert_eq!(ErrorCode::VersionMismatch.to_string(), "version mismatch");
    assert_eq!(ErrorCode::NotYourTurn.to_string(), "not your turn");
    assert_eq!(ErrorCode::IllegalMove.to_string(), "illegal move");
    assert_eq!(ErrorCode::GameNotFound.to_string(), "game not found");
    assert_eq!(ErrorCode::AuthFailed.to_string(), "authentication failed");
    assert_eq!(ErrorCode::Internal.to_string(), "internal error");
    assert_eq!(ErrorCode::InvalidRequest.to_string(), "invalid request");
    assert_eq!(ErrorCode::Busy.to_string(), "server busy");
}

#[test]
fn unknown_fields_are_ignored() {
    let json = r#"{"type":"hello","min_version":3,"max_version":3,"public_key":"pk","machine_code_hash":"mch","display_name":"Alice","client_name":"weiqi","client_version":"0.1.0","capabilities":[],"extra_field":42}"#;
    let msg: ClientMessage = serde_json::from_str(json).expect("未知字段应被忽略");
    assert_eq!(
        msg,
        ClientMessage::Hello {
            min_version: 3,
            max_version: 3,
            public_key: "pk".to_string(),
            machine_code_hash: "mch".to_string(),
            display_name: "Alice".to_string(),
            client_name: "weiqi".to_string(),
            client_version: "0.1.0".to_string(),
            capabilities: Vec::new(),
        }
    );

    let json = r#"{"type":"state","game_id":"g1","seq":0,"mov_number":0,"to_move":"black","last_move":null,"captures":{"black":0,"white":0,"captured":0},"clocks":{"black":{"main_left_secs":0,"byoyomi_left_secs":0,"periods_left":0,"in_byoyomi":false},"white":{"main_left_secs":0,"byoyomi_left_secs":0,"periods_left":0,"in_byoyomi":false},"to_move":"black","unlimited":true},"future":"x"}"#;
    let msg: ServerMessage = serde_json::from_str(json).expect("嵌套未知字段应被忽略");
    assert_eq!(
        msg,
        ServerMessage::State {
            game_id: "g1".to_string(),
            seq: 0,
            mov_number: 0,
            to_move: WireColor::Black,
            last_move: None,
            captures: CapturesDto { black: 0, white: 0 },
            clocks: unlimited_clocks(WireColor::Black),
        }
    );
}
