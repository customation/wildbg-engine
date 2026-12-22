// SPDX-License-Identifier: MIT
//! wildbg-engine — wildbg spoken as a Backgammon Engine Protocol engine.
//!
//! Upstream: <https://github.com/carsten-wenderdel/wildbg> (Apache-2.0 OR MIT),
//! forked to customation/wildbg. Its networks live in a separate repository
//! under CC0-1.0, so nothing here is encumbered at all.
//!
//! Where PureTD needed C compiled in and a board conversion asserted against
//! its own starting position, wildbg is a Rust library that already reads
//! GnuBG Position IDs. So this file is mostly protocol: the interesting part is
//! that `Position::from_id` and `bep-protocol`'s own codec are two independent
//! implementations of the same format, and the tests below hold them against
//! each other rather than trusting either.

mod eval;

use std::io;

use bep_protocol::contract::{error_codes, kinds, methods, Conventions, Describe, EngineIdentity,
    EvaluateParams, Level};
use bep_protocol::gnubg_ids::{decode_match_id, decode_position_id};
use bep_protocol::jsonrpc::{self, codes, FrameSink};
use serde_json::Value;

use eval::Engine;

const PROTOCOL_VERSION: &str = "0.1";

/// One forward pass, no lookahead: gnubg's 0-ply, XG's 1-ply. BEP declares the
/// XG convention.
const LEVEL_1PLY: &str = "1ply";

fn describe() -> Describe {
    Describe {
        protocol_version: PROTOCOL_VERSION.to_string(),
        engine: EngineIdentity {
            family: "wildbg".to_string(),
            display_name: "wildbg".to_string(),
            version: env!("CARGO_PKG_VERSION").to_string(),
            build: concat!("wildbg-engine ", env!("CARGO_PKG_VERSION")).to_string(),
        },
        max_parallel: 1,
        conventions: Conventions {
            ply_counting: "xg".to_string(),
            equity: "contract".to_string(),
        },
        levels: vec![Level {
            id: LEVEL_1PLY.to_string(),
            kind: kinds::PLY.to_string(),
            display_name: Some("wildbg".to_string()),
            ply_depth: Some(1),
            rollout: None,
            // Named explicitly, so a host is told what this engine answers
            // instead of discovering it from an error. The cube in every one
            // of them is Janowski's mathematics over the networks'
            // probabilities (see eval.rs); wildbg has no cube of its own.
            methods: Some(vec![
                methods::EVALUATE_POSITION.to_string(),
                methods::EVALUATE_CUBE.to_string(),
                methods::EVALUATE_MOVES.to_string(),
                methods::ANALYZE_MOVE.to_string(),
            ]),
            configurable: false,
            supports_progress: false,
            supports_cancel: false,
        }],
    }
}

fn handle(engine: &Engine, method: &str, params: &EvaluateParams, id: &Value) -> Value {
    // wildbg parses the position id itself for the networks; the decoded
    // board and match id are what the cube mathematics works from.
    let board = match decode_position_id(&params.position_id) {
        Ok(board) => board,
        Err(e) => return jsonrpc::error(Some(id), error_codes::INVALID_ID, &e.to_string()),
    };
    let context = match decode_match_id(&params.match_id) {
        Ok(context) => context,
        Err(e) => return jsonrpc::error(Some(id), error_codes::INVALID_ID, &e.to_string()),
    };
    if params.level != LEVEL_1PLY {
        return jsonrpc::error(
            Some(id),
            error_codes::UNKNOWN_LEVEL,
            &format!("unknown level {:?}", params.level),
        );
    }

    let result = match method {
        methods::EVALUATE_POSITION => engine
            .evaluate_position(&params.position_id, &board, &context)
            .and_then(|e| serde_json::to_value(e).map_err(|e| e.to_string())),
        methods::EVALUATE_CUBE => engine
            .evaluate_cube(&params.position_id, &board, &context)
            .and_then(|e| serde_json::to_value(e).map_err(|e| e.to_string())),
        methods::EVALUATE_MOVES | methods::ANALYZE_MOVE => {
            let (Some(die1), Some(die2)) = (params.die1, params.die2) else {
                return jsonrpc::error(Some(id), codes::INVALID_PARAMS, "die1 and die2 are required");
            };
            let (die1, die2) = if die1 <= die2 { (die1, die2) } else { (die2, die1) };
            if method == methods::EVALUATE_MOVES {
                engine
                    .evaluate_moves(&params.position_id, &params.match_id, &context, die1, die2)
                    .and_then(|moves| serde_json::to_value(moves).map_err(|e| e.to_string()))
            } else {
                let Some(played) = params.played_move.as_deref() else {
                    return jsonrpc::error(Some(id), codes::INVALID_PARAMS, "analyzeMove requires a move");
                };
                engine
                    .analyze_move(&params.position_id, &board, &params.match_id, &context, die1, die2, played)
                    .and_then(|analysis| serde_json::to_value(analysis).map_err(|e| e.to_string()))
            }
        }
        _ => unreachable!("dispatch matches evaluation methods only"),
    };

    match result {
        Ok(value) => jsonrpc::success(id, value),
        Err(message) => jsonrpc::error(Some(id), codes::INTERNAL_ERROR, &message),
    }
}

fn main() {
    let engine = match Engine::load() {
        Ok(engine) => engine,
        Err(message) => {
            eprintln!("wildbg-engine: {message}");
            std::process::exit(1);
        }
    };

    let sink = FrameSink::new(io::stdout());
    let stdin = io::stdin();
    let mut reader = stdin.lock();
    let send = |message: &Value| {
        if let Err(e) = sink.send(message) {
            eprintln!("cannot write to stdout ({e}); exiting");
            std::process::exit(1);
        }
    };

    loop {
        let message = match jsonrpc::read_message(&mut reader) {
            Ok(Some(Ok(message))) => message,
            Ok(Some(Err(parse_error))) => {
                send(&jsonrpc::error(None, codes::PARSE_ERROR, &parse_error.to_string()));
                continue;
            }
            Ok(None) => break,
            Err(io_error) => {
                eprintln!("stdin read failed: {io_error}");
                break;
            }
        };

        match message.method.as_str() {
            methods::DESCRIBE => {
                if let Some(id) = &message.id {
                    match serde_json::to_value(describe()) {
                        Ok(result) => send(&jsonrpc::success(id, result)),
                        Err(e) => {
                            send(&jsonrpc::error(Some(id), codes::INTERNAL_ERROR, &e.to_string()))
                        }
                    }
                }
            }
            methods::SHUTDOWN => {
                if let Some(id) = &message.id {
                    send(&jsonrpc::success(id, Value::Null));
                }
                std::process::exit(0);
            }
            methods::CANCEL => {}
            methods::EVALUATE_POSITION
            | methods::EVALUATE_CUBE
            | methods::EVALUATE_MOVES
            | methods::ANALYZE_MOVE => {
                let Some(id) = message.id else {
                    eprintln!("{} sent as a notification — ignored", message.method);
                    continue;
                };
                match serde_json::from_value::<EvaluateParams>(message.params.unwrap_or(Value::Null))
                {
                    Ok(params) => {
                        let reply = handle(&engine, &message.method, &params, &id);
                        send(&reply);
                    }
                    Err(e) => send(&jsonrpc::error(Some(&id), codes::INVALID_PARAMS, &e.to_string())),
                }
            }
            other => {
                if let Some(id) = &message.id {
                    send(&jsonrpc::error(
                        Some(id),
                        codes::METHOD_NOT_FOUND,
                        &format!("unknown method {other:?}"),
                    ));
                }
            }
        }
    }
}
