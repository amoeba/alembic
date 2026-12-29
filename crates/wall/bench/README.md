# Measuring capture on Linux

`bench.py` measures what showing clients in Wall costs, with the [test client](../../testclient/README.md) in place of the game. It runs in a headless GNOME of its own, with its own X display, settings and Wine prefix, so it doesn't touch your desktop or other clients. They do share the CPU and GPU.

It needs GNOME Shell, GCC, Wine and a GPU driver that reports GPU time in `/proc/<pid>/fdinfo`, like amdgpu. From the repository root:

```sh
cargo xtask build -p cork -p testclient
(cd crates/wall && cargo build --release --features bench)
python3 crates/wall/bench/bench.py --prefix ~/wall-bench-prefix --out results.jsonl
```

It compares these cases:

- `none`: without Wall.
- `plain`: Wall waits for the GPU before it hands each frame to gpui, and keeps copying for 30 ms after a client draws.
- `handoff`: the same, but it leaves that first wait to the GPU. This is what GPUs other than AMD's get.
- `fence`: it also waits until the client's frame is finished, and copies it once. This is what AMD's get.

`composited_fps` counts repeated copies of the same frame, so only compare it between cases that copy once.

`--check` looks for copies of unfinished frames instead: it compares each to the window 50 ms later, and counts those that differ as `wrong`. Use `--fps 5`, or the next frame can get in between. The case `unchecked` copies once without waiting, though no wrong copies have been seen from that either.

 The clients are covered by Wall unless you pass `--uncovered`. `--vsync` has them wait for the display, which only works with Wine's own Direct3D.

CPU and GPU are percentages of one core and of the GPU's time. The GPU slows down when there's little to do, so its percentages are only good for comparing similar loads. `composite_latency_ms` starts when the copy is submitted, so it leaves out how long it took to hear that the client drew.
