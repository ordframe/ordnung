# Local review trial: Qwen3-4B-Instruct-2507

On the 12 synthetic defect/fix pairs in this checkout, two-pass review
located **1 of 12 defects (8.3% recall)**. It flagged none of the 12 fixes.
The only reported finding correctly identified the missing `await` in
`src/profileHandler.js:5`. One correct finding is too little evidence to
estimate precision reliably. Do not treat a clean review as approval.

The verifier rejected a candidate in the Rust ledger defect and candidates
on two clean fixes. The other ten missed defects had no reported candidate
to verify. A stronger first pass is the priority.

This was a development run, not a held-out evaluation. An earlier run had
a timeout and no confirmed findings. The completed run followed a prompt
revision and a timeout increase. All 24 invocations completed in 268 seconds
total, without protocol or runtime errors. The test used synthetic diffs
without Git context, static checks or Docker tests. It does not measure
the combined system.

Runtime: llama.cpp b13721, one slot, 8192-token context, loopback only.
Model: Unsloth Q4_K_M GGUF, SHA-256
`3605803b982cb64aead44f6c1b2ae36e3acdb41d8e46c8a94c6533bc4c67e597`.
With the same model already served locally on port 8080:

```sh
python3 benchmarks/benchmark.py --ordnung target/debug/ordnung \
  --live --approve-external-api --base-url http://127.0.0.1:8080/v1 \
  --model Qwen3-4B-Instruct-2507 --api-key-env '' --verify on \
  --timeout-seconds 240 --run-timeout 500 --max-output-tokens 850 \
  --report benchmarks/results/local-qwen3.json
```
