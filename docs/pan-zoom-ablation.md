# Pan and zoom GPU ablation (Apple Silicon)

This branch is a diagnostic, not a fix. With no `SHEET_BENCH_ABLATE` set it
renders normally. Set a single value or a comma-separated list such as
`dots,world`. Each setting intentionally removes some of the output:

| Value | What is removed |
| --- | --- |
| `dots` | The tiled canvas dot background |
| `world` | All document content inside the camera, including text, images and authored effects |
| `overlay` | The canvas overlay (selection outlines and other guides inside the canvas) |
| `chrome` | Sheet-painted dock, canvas controls, sidebars and corner controls; not AppKit traffic lights or material |
| `shadow` | The Sheet-painted canvas card shadow; not the native window shadow |
| `all` | All five categories; a small camera-linked marker remains so the near-blank canvas still changes on pan/zoom input |

Use the fork's scratch checkout, not the working checkout. Run from
`apps/native` with the display awake, the window unobscured on the same
Retina display, and other work paused. Instruments and Xcode are not needed.

Paste this block in Bash. For optional GPU frequency, active residency and
power (mW), set `power=1`. This uses `sudo powermetrics`; leave it off if
sudo is unavailable. Samples include setup and idle, so compare only those
inside the active replay window.

```bash
rustup run 1.99.1 cargo build --locked --release -p sheet --features tooling,rune/frame-profile
power=0
if [ "$power" = 1 ]; then sudo -v || exit; fi
out="$HOME/.cache/sheet-perf/pan-zoom-ablation-$(date +%s)"
mkdir -p "$out"
git rev-parse HEAD > "$out/ref.txt"
for round in 1 2 3; do
    order="baseline dots world overlay chrome shadow all"
    if [ "$round" = 2 ]; then order="all shadow chrome overlay world dots baseline"; fi
    for arm in $order; do
        for scenario in stock-pan-zoom dense-pan-zoom images-pan-zoom effects-pan-zoom; do
            run="$out/$round-$arm"
            mkdir -p "$run"
            if [ "$power" = 1 ]; then
                sudo -n powermetrics --samplers gpu_power -i 1000 -n 45 \
                    > "$run/$scenario.powermetrics.txt" 2>&1 &
                meter=$!
            fi
            status=0
            (
                unset SHEET_BENCH_ABLATE
                export RUNE_WHOLE_FRAMES=1
                if [ "$arm" != baseline ]; then export SHEET_BENCH_ABLATE="$arm"; fi
                python3 scripts/bench-canvas-gpu.py target/release/sheet --frontmost \
                    --scenarios "$scenario" --active-seconds 20 --raw-dir "$run" \
                    --output "$run/$scenario.json"
            ) || status=$?
            if [ "$power" = 1 ]; then wait "$meter" || exit; fi
            if [ "$status" != 0 ]; then exit "$status"; fi
        done
    done
done
tar -czf "$out.tgz" -C "$(dirname "$out")" "$(basename "$out")"
```

Start with round 1 if time is limited. Send the archive including the
`frames.jsonl` and `frames.jsonl.metal.jsonl` pairs. In the active results,
verify identical drawable sizes and 2× scale in the raw logs; compare full and
partial frames, frame-entry gap median/p95 (not display scan-out), Metal submissions, and
`gpu_exec_ms_per_frame`. This last number sums Sheet command-buffer execution
time and divides by the number of logged frames; it does not include
WindowServer. If frame counts, whole/partial mix, or drawable sizes differ,
do not attribute the difference to the removed draw category alone. Costs
can interact and should not be summed. The procedure forces whole frames in
every arm. Check that `all` still presents at the baseline cadence (around
120 Hz on the M5 Pro); forcing whole frames does not itself force a present.
These arms intentionally change pixels
and cannot be shipped as optimizations.
