//! Asking wildbg for evaluations, and turning its answers into the contract.
//!
//! wildbg reports six outcome probabilities that sum to one — win normal,
//! gammon and backgammon, and the same three for losing. The evaluation
//! contract wants five: an overall win probability and the gammon/backgammon
//! pairs, with normal wins implied. Converting is arithmetic, but the direction
//! is not: wildbg's `all_positions_after_moving` returns positions ALREADY
//! SWITCHED to the opponent's view, so a candidate's evaluation is from the
//! side that did not move and everything has to be turned back around before it
//! is ranked or reported.
//!
//! wildbg's networks say how a position ends when it is played out without the
//! doubling cube. Everything about the cube — the cubeful equity of a position,
//! the no-double / take / pass equities of a cube decision, and the equity a
//! play is ranked by under a cube and a match score — is the `janowski-cube`
//! crate's mathematics applied to those probabilities. Results are therefore
//! "wildbg's probabilities with Janowski cube mathematics".

use std::path::PathBuf;

use bep_protocol::contract::{
    CubeEvaluation, MoveAnalysis, MoveHint, MovesEvaluation, PositionEvaluation,
};
use bep_protocol::gnubg_ids::{decode_position_id, position_id_storage_base64, Board, MatchContext};
use bep_protocol::notation as played_notation;
use janowski_cube::bep as cube;
use logic::bg_move::BgMove;
use engine::composite::CompositeEvaluator;
use engine::dice::Dice;
use engine::evaluator::Evaluator;
use engine::position::Position;
use engine::probabilities::Probabilities;

/// Where the nets sit in an installed pack: beside the executable.
const CONTACT_NET: &str = "contact.onnx";
const RACE_NET: &str = "race.onnx";
const NETS_ENV: &str = "WILDBG_NETS";

pub struct Engine {
    evaluator: CompositeEvaluator,
}

impl Engine {
    pub fn load() -> Result<Self, String> {
        let dir = match std::env::var(NETS_ENV) {
            Ok(value) if !value.is_empty() => PathBuf::from(value),
            _ => beside_executable()?,
        };
        let contact = dir.join(CONTACT_NET);
        let race = dir.join(RACE_NET);
        for path in [&contact, &race] {
            if !path.exists() {
                return Err(format!(
                    "network not found at {}. Point {NETS_ENV} at a directory holding \
                     {CONTACT_NET} and {RACE_NET}, or place them beside the executable.",
                    path.display()
                ));
            }
        }
        let evaluator = CompositeEvaluator::from_file_paths_optimized(
            &contact.to_string_lossy(),
            &race.to_string_lossy(),
        )
        .map_err(|e| format!("could not load networks from {}: {e}", dir.display()))?;
        Ok(Self { evaluator })
    }

    pub fn evaluate_position(
        &self,
        position_id: &str,
        board: &Board,
        context: &MatchContext,
    ) -> Result<PositionEvaluation, String> {
        let p = self.evaluator.eval(&Position::from_id(position_id));
        cube::position_evaluation(&for_cube(&p)?, board, context).map_err(|e| e.to_string())
    }

    pub fn evaluate_cube(
        &self,
        position_id: &str,
        board: &Board,
        context: &MatchContext,
    ) -> Result<CubeEvaluation, String> {
        let p = self.evaluator.eval(&Position::from_id(position_id));
        cube::cube_evaluation(&for_cube(&p)?, board, context).map_err(|e| e.to_string())
    }

    pub fn evaluate_moves(
        &self,
        position_id: &str,
        match_id: &str,
        context: &MatchContext,
        die1: i32,
        die2: i32,
    ) -> Result<MovesEvaluation, String> {
        let ranked = self.ranked(position_id, match_id, context, die1, die2)?;
        Ok(MovesEvaluation {
            die1,
            die2,
            alternatives: ranked.into_iter().map(|(hint, _)| hint).collect(),
        })
    }

    /// The played move beside the best one. The played move is found by the
    /// position it leads to, not by its text: the same play is written many
    /// ways, and a text that merely fails to match must not be mistaken for
    /// some other move.
    #[allow(clippy::too_many_arguments)]
    pub fn analyze_move(
        &self,
        position_id: &str,
        board: &Board,
        match_id: &str,
        context: &MatchContext,
        die1: i32,
        die2: i32,
        played: &str,
    ) -> Result<MoveAnalysis, String> {
        let ranked = self.ranked(position_id, match_id, context, die1, die2)?;
        let reached = played_notation::other_side(
            &played_notation::apply(board, played)
                .map_err(|e| format!("played move {played:?}: {e}"))?,
        );
        let best = ranked.first().map(|(hint, _)| hint.clone()).ok_or("no legal play to analyse")?;
        let played = ranked
            .iter()
            .find(|(_, resulting)| *resulting == reached)
            .map(|(hint, _)| hint.clone())
            .ok_or_else(|| format!("{played:?} is not a legal play of {die1}-{die2} in {position_id}"))?;
        Ok(MoveAnalysis { played, best })
    }

    /// Every legal play, best first, each with the position it leads to as
    /// the opponent sees it.
    fn ranked(
        &self,
        position_id: &str,
        match_id: &str,
        context: &MatchContext,
        die1: i32,
        die2: i32,
    ) -> Result<Vec<(MoveHint, Board)>, String> {
        if !(1..=6).contains(&die1) || !(1..=6).contains(&die2) {
            return Err(format!("dice {die1}-{die2} are not both 1..6"));
        }
        let position = Position::from_id(position_id);
        let dice = Dice::new(die1 as usize, die2 as usize);

        // Already switched to the opponent's view, per wildbg's contract.
        let candidates = position.all_positions_after_moving(&dice);
        if candidates.is_empty() {
            return Err("no legal play for these dice".to_string());
        }

        let mut scored: Vec<(f64, Probabilities, Position, Board)> = Vec::new();
        for (resulting, p) in self.evaluator.eval_batch(candidates) {
            // The probabilities and the resulting board are both the
            // opponent's, who is now on roll. The play is worth what that
            // leaves them — cube, score and all — negated.
            let board = decode_position_id(&resulting.position_id())
                .map_err(|e| format!("wildbg produced an unreadable position: {e}"))?;
            let equity = cube::equity_after_move(&for_cube(&p)?, &board, context)
                .map_err(|e| e.to_string())?;
            scored.push((equity, p, resulting, board));
        }
        scored.sort_by(|a, b| b.0.partial_cmp(&a.0).unwrap_or(std::cmp::Ordering::Equal));

        let best_equity = scored[0].0;
        let storage_id = position_id_storage_base64(position_id).unwrap_or_default();
        let evaluated_utc = now_utc();

        Ok(scored
            .iter()
            .enumerate()
            .map(|(rank, (equity, p, resulting, board))| {
                let ours = invert(p);
                let hint = MoveHint {
                    gnubg_position_id: storage_id.clone(),
                    gnubg_match_id: match_id.to_string(),
                    die1,
                    die2,
                    evaluation_engine_id: 0,
                    plies: 1,
                    rank: rank as i32 + 1,
                    move_notation: notation(&position, resulting, &dice),
                    equity: *equity,
                    error_vs_best: best_equity - *equity,
                    win_prob: ours.win() as f64,
                    win_gammon: (ours.win_gammon + ours.win_bg) as f64,
                    win_backgammon: ours.win_bg as f64,
                    lose_gammon: (ours.lose_gammon + ours.lose_bg) as f64,
                    lose_backgammon: ours.lose_bg as f64,
                    evaluated_utc: evaluated_utc.clone(),
                };
                (hint, *board)
            })
            .collect())
    }
}

/// Notation tokens, as every GammonBase evaluator writes them.
const BAR: &str = "bar";
const OFF: &str = "off";
/// wildbg's `MoveDetail` numbers the bar 25 and bearing off 0.
const BAR_PIP: usize = 25;
const OFF_PIP: usize = 0;

/// The play that turns `before` into `after`, one part per checker movement:
/// `8/5 6/5`, `bar/20`, `6/off`.
///
/// wildbg identifies a play by the position it leads to; `BgMove` is its own
/// reconstruction of the checker movements, the one its web API answers with.
/// `after` is as `all_positions_after_moving` returns it, already switched to
/// the opponent's side, so it is switched back before the two are compared.
fn notation(before: &Position, after: &Position, dice: &Dice) -> String {
    let point = |pip: usize| match pip {
        BAR_PIP => BAR.to_string(),
        OFF_PIP => OFF.to_string(),
        pip => pip.to_string(),
    };
    BgMove::new(before, &after.sides_switched(), dice)
        .into_details()
        .iter()
        .map(|detail| format!("{}/{}", point(detail.from()), point(detail.to())))
        .collect::<Vec<_>>()
        .join(" ")
}

/// The same six outcomes, seen from the other side of the board.
fn invert(p: &Probabilities) -> Probabilities {
    Probabilities {
        win_normal: p.lose_normal,
        win_gammon: p.lose_gammon,
        win_bg: p.lose_bg,
        lose_normal: p.win_normal,
        lose_gammon: p.win_gammon,
        lose_bg: p.win_bg,
    }
}

/// wildbg's six outcomes as the five nested probabilities the cube
/// mathematics takes.
///
/// Nested means `win_gammon` counts every gammon including backgammons, and
/// `win` counts every win. wildbg keeps them disjoint, so the wider categories
/// are sums rather than direct copies — treating them as direct copies
/// understates gammon rates, which is exactly the kind of error that looks
/// plausible on screen.
fn for_cube(p: &Probabilities) -> Result<janowski_cube::Probabilities, String> {
    janowski_cube::Probabilities::new(
        unit(p.win()),
        unit(p.win_gammon + p.win_bg),
        unit(p.win_bg),
        unit(p.lose_gammon + p.lose_bg),
        unit(p.lose_bg),
    )
    .map_err(|e| format!("the network's output is not usable: {e}"))
}

/// Single-precision sums of outcomes that add up to one can land a rounding
/// error outside 0..1. Anything further out is the network's fault and is left
/// for the cube mathematics to refuse.
fn unit(probability: f32) -> f64 {
    const ROUNDING: f64 = 1e-5;
    let value = f64::from(probability);
    if (-ROUNDING..0.0).contains(&value) {
        0.0
    } else if value > 1.0 && value <= 1.0 + ROUNDING {
        1.0
    } else {
        value
    }
}

fn now_utc() -> String {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let (days, rem) = (secs / 86_400, secs % 86_400);
    let z = days as i64 + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    format!("{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}Z", rem / 3600, (rem % 3600) / 60, rem % 60)
}

fn beside_executable() -> Result<PathBuf, String> {
    let exe = std::env::current_exe().map_err(|e| format!("cannot locate this executable: {e}"))?;
    Ok(exe
        .parent()
        .ok_or_else(|| "this executable has no parent directory".to_string())?
        .to_path_buf())
}

#[cfg(test)]
mod tests {
    use bep_protocol::gnubg_ids::{decode_position_id, encode_position_id};
    use engine::position::Position;

    const OPENING: &str = "4HPwATDgc/ABMA";

    /// wildbg and bep-protocol each implement the Position ID format
    /// independently. Neither is checked against the other anywhere else, and a
    /// disagreement would mean this engine evaluated a different board from the
    /// one the host asked about — a legal position, so nothing would look wrong.
    #[test]
    fn the_two_position_id_codecs_agree() {
        for id in [OPENING, "sHPwATDgc/ABMA", "4PPgAWDgc/ABMA"] {
            let ours = Position::from_id(id);
            assert_eq!(ours.position_id(), id, "wildbg does not round-trip {id}");
            let theirs = decode_position_id(id).expect("bep-protocol decodes it");
            assert_eq!(
                encode_position_id(&theirs).expect("bep-protocol re-encodes it"),
                id,
                "bep-protocol does not round-trip {id}"
            );
        }
    }

    /// A play is written as checker movements, in the shape the gnubg
    /// evaluator writes them, and every legal play of a roll gets a distinct
    /// one that leads to a distinct position.
    #[test]
    fn plays_are_written_as_checker_movements() {
        use super::notation;
        use engine::dice::Dice;
        use std::collections::HashSet;

        let opening = Position::from_id(OPENING);
        let dice = Dice::new(3, 1);
        let written: Vec<String> = opening
            .all_positions_after_moving(&dice)
            .iter()
            .map(|after| notation(&opening, after, &dice))
            .collect();
        assert!(written.iter().any(|n| n == "8/5 6/5"), "{written:?}");
        assert_eq!(written.iter().collect::<HashSet<_>>().len(), written.len());

        let doubles = Dice::new(6, 6);
        for after in opening.all_positions_after_moving(&doubles) {
            let n = notation(&opening, &after, &doubles);
            assert_eq!(n.split(' ').count(), 4, "{n}");
        }
    }

    /// Entering from the bar and bearing off use the words, not wildbg's
    /// internal 25 and 0.
    #[test]
    fn the_bar_and_bearing_off_are_named() {
        use super::notation;
        use engine::dice::Dice;
        use engine::pos;

        let on_the_bar = pos!(x 25:1, 6:2; o 1:2);
        let dice = Dice::new(2, 1);
        let written: Vec<String> = on_the_bar
            .all_positions_after_moving(&dice)
            .iter()
            .map(|after| notation(&on_the_bar, after, &dice))
            .collect();
        assert!(written.iter().all(|n| n.starts_with("bar/")), "{written:?}");

        let bearing_off = pos!(x 2:1, 1:1; o 24:2);
        let mut written: Vec<String> = bearing_off
            .all_positions_after_moving(&dice)
            .iter()
            .map(|after| notation(&bearing_off, after, &dice))
            .collect();
        written.sort();
        // Both checkers off, or the back one stepped down and one borne off.
        assert_eq!(written, ["2/1 1/off", "2/off 1/off"]);
    }

    /// The opening position is symmetric, so both sides hold fifteen checkers
    /// and neither has borne any off — a cheap check that `from_id` produced a
    /// real board rather than an empty one.
    #[test]
    fn the_opening_position_is_a_full_board() {
        let position = Position::from_id(OPENING);
        assert_eq!(position.position_id(), OPENING);
    }
}
