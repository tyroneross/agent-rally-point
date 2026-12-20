# Measuring assignment through integration

Four concurrent model requests had the lowest median time on both Macs in this small trial. Two requests beat four in one of two rounds on each Mac. Repeat on representative coding tasks before choosing a default.

## Run the benchmark

From a Rally checkout with the CLI on PATH, start with deterministic responses. The optional live run uses paid Claude CLI calls. Each round makes 12 requests when all trials complete.

```sh
python3 scripts/rally_delivery_bench.py --rounds 2
python3 scripts/rally_delivery_bench.py --rounds 2 --serial-control
python3 scripts/rally_delivery_bench.py --rounds 2 --claude claude-haiku-5-5
```

Each trial uses a fresh disposable Git repository. The timer starts before the lead claims the destination. Four assignments convert dollar amounts to integer cents for distinct rows of one CSV file. The concurrency limit changes from one to two to four and reverses in the next round. The serial control limits execution to one ready assignment at every width.

Python handles Rally commands on behalf of worker identities. Each worker reads an addressed handoff, accepts it, obtains one row, validates it and posts the candidate digest against the original ID. The lead checks all four replies, previews disjoint edits, checks write authority and the base, applies the preview and verifies the entire file. The timer stops at verification. Repository initialization, release and cleanup are outside the timer. The model has no tools and never runs generated code.

The JSON report includes per-run timings, observed models, candidate digests and correlated event IDs. Failed trials, different base commits or inconsistent observed models suppress the comparison. The fixture checks exact bytes, including missing or duplicate rows. It cannot measure semantic code conflicts, duplicated reasoning or independent agent discovery.

## Two-Mac trial

Both Macs used installed Rally 0.2.13+d7fa77b, base `09c31ded481800d4e135a8a527fa38650f9f8472` and provider-reported `claude-haiku-5-5`. The machines ran separate rooms concurrently. Each cell gives both elapsed times in seconds in round order, then the median.

| Machine | One at a time | Two at a time | Four at a time |
|---|---|---|---|
| MacBook Pro | 12.41, 12.05 → 12.23 | 5.06, 4.85 → 4.95 | 3.10, 6.40 → 4.75 |
| Mac Studio | 12.18, 8.13 → 10.16 | 4.35, 5.29 → 4.82 | 5.42, 2.63 → 4.03 |

Initially all six trials failed exact acceptance. Observed responses included an extra header and an incorrect zone label. A clearer example improved that to nine of twelve passing trials. The final version required a structured row from the provider and retained exact validation. All twelve trials passed, covering 48 model responses. All twelve offline serial controls also passed. These samples do not establish a stable optimal team size or cross-device transfer performance.
