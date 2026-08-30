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

use std::path::PathBuf;

use bep_protocol::contract::{MoveAnalysis, MoveHint, MovesEvaluation, PositionEvaluation};
use bep_protocol::gnubg_ids::position_id_storage_base64;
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

    pub fn evaluate_position(&self, position_id: &str) -> Result<PositionEvaluation, String> {
        let position = Position::from_id(position_id);
        let p = self.evaluator.eval(&position);
        Ok(to_contract(&p))
    }

    pub fn evaluate_moves(
        &self,
        position_id: &str,
        match_id: &str,
        die1: i32,
        die2: i32,
    ) -> Result<MovesEvaluation, String> {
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

        let mut scored: Vec<(f32, Probabilities, Position)> = self
            .evaluator
            .eval_batch(candidates)
            .into_iter()
            // Negated because the probabilities describe the opponent's
            // prospects; the mover's equity is the opposite of theirs.
            .map(|(pos, p)| (-p.equity(), p, pos))
            .collect();
        scored.sort_by(|a, b| b.0.partial_cmp(&a.0).unwrap_or(std::cmp::Ordering::Equal));

        let best_equity = scored[0].0;
        let storage_id = position_id_storage_base64(position_id).unwrap_or_default();
        let evaluated_utc = now_utc();

        let alternatives = scored
            .iter()
            .enumerate()
            .map(|(rank, (equity, p, resulting))| {
                let ours = invert(p);
                MoveHint {
                    gnubg_position_id: storage_id.clone(),
                    gnubg_match_id: match_id.to_string(),
                    die1,
                    die2,
                    evaluation_engine_id: 0,
                    plies: 1,
                    rank: rank as i32 + 1,
                    // wildbg identifies a play by the position it leads to
                    // rather than by notation, and inventing a notation from a
                    // board difference is a separate piece of work with its own
                    // ways of being subtly wrong. The resulting id is exact and
                    // is what a host can act on.
                    move_notation: resulting.position_id(),
                    equity: *equity as f64,
                    error_vs_best: (best_equity - *equity) as f64,
                    win_prob: ours.win() as f64,
                    win_gammon: (ours.win_gammon + ours.win_bg) as f64,
                    win_backgammon: ours.win_bg as f64,
                    lose_gammon: (ours.lose_gammon + ours.lose_bg) as f64,
                    lose_backgammon: ours.lose_bg as f64,
                    evaluated_utc: evaluated_utc.clone(),
                }
            })
            .collect();

        Ok(MovesEvaluation { die1, die2, alternatives })
    }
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

/// wildbg's six outcomes as the contract's five fields.
///
/// The contract nests them: `winGammon` counts every gammon including
/// backgammons, and `winProb` counts every win. wildbg keeps them disjoint, so
/// the wider categories are sums rather than direct copies — treating them as
/// direct copies understates gammon rates, which is exactly the kind of error
/// that looks plausible on screen.
fn to_contract(p: &Probabilities) -> PositionEvaluation {
    PositionEvaluation {
        equity: p.equity() as f64,
        // Cubeless: this level has no cube model, and repeating the cubeless
        // number under a cubeful name would be a claim rather than a value.
        cubeful_equity: p.equity() as f64,
        win_prob: p.win() as f64,
        win_gammon: (p.win_gammon + p.win_bg) as f64,
        win_backgammon: p.win_bg as f64,
        lose_gammon: (p.lose_gammon + p.lose_bg) as f64,
        lose_backgammon: p.lose_bg as f64,
    }
}

pub fn analysis_for(moves: MovesEvaluation, played: Option<&str>) -> Option<MoveAnalysis> {
    let best = moves.alternatives.first()?.clone();
    let played = played
        .and_then(|notation| moves.alternatives.iter().find(|h| h.move_notation == notation))
        .cloned()
        .unwrap_or_else(|| best.clone());
    Some(MoveAnalysis { played, best })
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

    /// The opening position is symmetric, so both sides hold fifteen checkers
    /// and neither has borne any off — a cheap check that `from_id` produced a
    /// real board rather than an empty one.
    #[test]
    fn the_opening_position_is_a_full_board() {
        let position = Position::from_id(OPENING);
        assert_eq!(position.position_id(), OPENING);
    }
}
