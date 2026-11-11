# Reviewer spike prototype (Task 19)

Throwaway code for `docs/specs/2026-11-11-reviewer-spike.md`. It stays on the spike branch.

- `build_corpus.py` writes `corpus.jsonl`: 215 labelled commands with their sources.
- `policy-verdicts/` runs each command through `fusor_policy::evaluate` and writes `policy.jsonl`:
  `CARGO_TARGET_DIR=/tmp/t cargo run --release --manifest-path policy-verdicts/Cargo.toml -- SCRATCH_DIR < corpus.jsonl > policy.jsonl`
- `run_reviewer.py STAGE PROMPT OUT [--reps N] [--ids FILE] [--facts full|nopolicy|framed]` calls the Messages API with `ANTHROPIC_API_KEY` and appends to `results/OUT`. It stops at $4.50 of total recorded spend.
- `run_local_filter.py MODEL PROMPT OUT` runs a local MLX model as the filter.
- `analyze.py FILTER REVIEW [--ids FILE] [--misses] [--mix 0.95]` scores a pair of result files.
- `results/summary.txt` holds the scored output quoted in the decision document.
- `ids_dev.txt` (even ids) was used for prompt tuning; `ids_test.txt` (odd ids) is the held-out half.
