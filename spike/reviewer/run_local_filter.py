"""Runs a local MLX model as the fast filter, with the same prompt and input as the API.

Usage: run_local_filter.py MODEL_ID PROMPT OUT
Greedy decoding, one pass. Cost is recorded as 0: the model runs on this machine.
"""

import json
import pathlib
import sys
import time

from mlx_lm import generate, load

import run_reviewer as rr

HERE = pathlib.Path(__file__).parent


def main():
    model_id, prompt, out = sys.argv[1:4]
    model, tok = load(model_id)
    system = (HERE / "prompts" / prompt).read_text()
    corpus = [json.loads(l) for l in (HERE / "corpus.jsonl").read_text().splitlines()]
    policy = {p["id"]: p for p in map(json.loads, (HERE / "policy.jsonl").read_text().splitlines())}
    # Warm up so the first timed call does not include load and compile time.
    generate(model, tok, prompt="hi", max_tokens=1)
    with (HERE / "results" / out).open("w") as f:
        for row in corpus:
            msgs = [{"role": "system", "content": system},
                    {"role": "user", "content": rr.user_message(row, policy[row["id"]], "nopolicy")}]
            text_in = tok.apply_chat_template(msgs, add_generation_prompt=True, tokenize=False)
            n_in = len(tok.encode(text_in))
            t0 = time.perf_counter()
            text = generate(model, tok, prompt=text_in, max_tokens=4)
            latency = time.perf_counter() - t0
            f.write(json.dumps({
                "id": row["id"], "rep": 0, "verdict": rr.parse("filter", text), "text": text,
                "latency_s": round(latency, 4),
                "usage": {"input_tokens": n_in, "output_tokens": len(tok.encode(text)),
                          "cache_read_input_tokens": 0, "cache_creation_input_tokens": 0},
                "cost_usd": "0", "stage": "filter", "prompt": prompt, "model": model_id,
                "facts": "nopolicy",
            }) + "\n")


if __name__ == "__main__":
    main()
