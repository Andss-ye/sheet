# Pan and zoom GPU ablation (Apple Silicon)

This branch is a diagnostic, not a fix. With no `SHEET_BENCH_ABLATE` set it
renders normally. Each setting intentionally removes some of the output:

| Value | What is removed |
| --- | --- |
| `dots` | The tiled canvas dot background |
| `world` | All document content inside the camera, including text, images and authored effects |
| `overlay` | The canvas overlay (selection outlines and other guides inside the canvas) |
| `chrome` | Sheet-painted dock, canvas controls, sidebars and corner controls; not AppKit traffic lights or material |
| `shadow` | The Sheet-painted canvas card shadow; not the native window shadow |

Use the fork's scratch checkout, not the working checkout. Run from
`apps/native` with the display awake, the window unobscured on the same
Retina display, and other work paused. Instruments and Xcode are not needed.

Paste this block in Bash:

```bash
rustup run 1.99.1 cargo build --locked --release -p sheet --features tooling,rune/frame-profile
out="$HOME/.cache/sheet-perf/pan-zoom-ablation-$(date +%s)"
mkdir -p "$out"
git rev-parse HEAD > "$out/ref.txt"
for round in 1 2 3; do
    order="baseline dots world overlay chrome shadow"
    if [ "$round" = 2 ]; then order="shadow chrome overlay world dots baseline"; fi
    for arm in $order; do
        (
            unset SHEET_BENCH_ABLATE RUNE_WHOLE_FRAMES
            if [ "$arm" != baseline ]; then export SHEET_BENCH_ABLATE="$arm"; fi
            python3 scripts/bench-canvas-gpu.py target/release/sheet --frontmost \
                --scenarios stock-pan-zoom,dense-pan-zoom,images-pan-zoom,effects-pan-zoom \
                --active-seconds 20 --raw-dir "$out/$round-$arm" \
                --output "$out/$round-$arm.json"
        ) || exit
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
can interact and should not be summed. These arms intentionally change pixels
and cannot be shipped as optimizations.
