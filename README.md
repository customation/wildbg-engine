# wildbg-engine

wildbg spoken as a [Backgammon Engine Protocol](https://github.com/customation/backgammon-engine-protocol)
engine: JSON-RPC 2.0 over stdin/stdout.

## Provenance and licence

The engine is Carsten Wenderdel's [wildbg](https://github.com/carsten-wenderdel/wildbg),
dual licensed **Apache-2.0 OR MIT**, forked to
[customation/wildbg](https://github.com/customation/wildbg). Its networks live
in a separate repository under **CC0-1.0** — public domain — so nothing in this
pack is encumbered.

This wrapper is MIT.

## What it answers

`describe` reports one level, `1ply`: a single forward pass with no lookahead,
which is gnubg's 0-ply and XG's 1-ply.

wildbg's networks give the six ways a game can end when it is played out
without the doubling cube. Everything about the cube is computed from those by
the [`janowski-cube`](https://github.com/customation/backgammon-engine-protocol/tree/main/janowski-cube)
crate — Janowski's model for money play, and the same interpolation over the
Kazaross-XG2 match equity table for match play:

- `evaluateCube` answers with no-double, double/take and double/pass equities
  and the cube action, at any score up to 25-away;
- `evaluatePosition` reports the cubeful equity alongside the cubeless one;
- `evaluateMoves` and `analyzeMove` rank plays by what they are worth under
  the cube and the score in the match id.

These are **wildbg's probabilities with Janowski cube mathematics**; wildbg has
no cube of its own.

`moveNotation` is the play as checker movements — `8/5 6/5`, `bar/20`,
`6/off` — one part per movement, the shape every GammonBase evaluator writes.
wildbg identifies a play by the position it leads to; the movements are its own
reconstruction (`logic::bg_move::BgMove`), the one its web API answers with.

## Size, and why it is what it is

The networks are tiny — `contact.onnx` is 126 KB and `race.onnx` 13 KB, 139 KB
together. The binary is not: it links `tract`, a general ONNX runtime, and comes
out around **26 MB**.

That is worth stating plainly because it inverts the obvious expectation. Next
to it, `puretd-engine` ships a **383 KB** binary with 2 MB of weights — smaller
in total than wildbg's executable alone — because PureTD's forward pass is
hand-written C over a flat weights file rather than a general graph interpreter.

Separate the two numbers, though, because they lead to different conclusions.
Compiled code compresses well, so the packs CI publishes are:

| pack | download | on disk |
|---|---|---|
| wildbg | 6.8 – 8.5 MB | ~26 MB |
| PureTD | 2.1 MB | ~2.4 MB |

So the download sits inside the ~10 MB the engine distribution design assumes —
it is the installed footprint that is an order of magnitude heavier, and engines
accumulate on disk as versions add up. wildbg is shippable as it stands; the
runtime is worth attacking for the space it occupies rather than for the time it
takes to fetch.

## Building

Needs the fork checked out beside this repository, plus the protocol:

```
git clone https://github.com/customation/wildbg
git clone https://github.com/customation/backgammon-engine-protocol bep
git clone https://github.com/customation/wildbg-engine
cd wildbg-engine
cargo build --release
```

Then put `contact.onnx` and `race.onnx` beside the binary, or point
`WILDBG_NETS` at the directory holding them.

## Correctness

wildbg and `bep-protocol` each implement the GnuBG Position ID format
independently, and nothing else in either project checks one against the other.
A disagreement would mean this engine evaluated a different board from the one
the host asked about — a legal position, so nothing would look wrong. `cargo
test` holds the two codecs against each other.

As a cross-engine check, wildbg and PureTD generate exactly the same number of
legal plays for the opening position on 3-1, 6-5, 4-2 and 5-5 (16, 7, 18 and 4),
which is two independently written move generators agreeing.
