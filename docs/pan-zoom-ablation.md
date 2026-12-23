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
| `text` | Document glyph runs, including their inline decorations |
| `images` | Document bitmap/media content and CSS URL backgrounds (not inline SVG) |
| `fills` | Document box fills and gradient backgrounds |
| `edges` | Document box borders, corner radii and overflow clips; rectangular image cropping remains |
| `effects` | Authored shadows, blur, brightness and backdrop blur (not native window material) |
| `layers` | Eligible editor frame texture caches, including raster-cache reuse; does not disable CSS effects' own passes |

Use the fork's scratch checkout, not the working checkout. Run from
`apps/native` with the display awake, the window unobscured on the same
Retina display, and other work paused. Instruments and Xcode are not needed.

Build first. Then paste the batch block in Bash from `apps/native` as the
logged-in desktop user. It asks for Andres's sudo password once to start a
continuous 1 s GPU power capture. Leave Sheet frontmost and unoccluded
throughout; do not use the desktop during the batch.

```bash
rustup run 1.99.1 cargo build --locked --release -p sheet --features tooling,rune/frame-profile
```

```bash
(
out="$HOME/.cache/sheet-perf/pan-zoom-ablation-$(date +%s)"
mkdir -p "$out" || exit
git rev-parse HEAD > "$out/ref.txt"
sudo -v || exit
sudo -n powermetrics --samplers gpu_power -i 1000 > "$out/pm.txt" &
meter=$!
trap 'kill -TERM "$meter" 2>/dev/null; wait "$meter" 2>/dev/null' EXIT
trap 'exit 130' INT
trap 'exit 143' TERM

run_arm() (
    round=$1 arm=$2 scenario=$3
    id="$round-$arm-$scenario"
    run="$out/$id"
    unset SHEET_BENCH_ABLATE
    if [ "$arm" != baseline ]; then export SHEET_BENCH_ABLATE="$arm"; fi
    mkdir -p "$run" || exit
    python3 scripts/bench-canvas-gpu.py target/release/sheet --frontmost --require-whole \
        --scenarios "$scenario" --active-seconds 12 --raw-dir "$run" \
        --times "$out/times.txt" --run-id "$id" --output "$run/result.json"
)

for round in 1 2; do
    order="baseline dots world text images fills edges effects layers overlay chrome shadow all"
    if [ "$round" = 2 ]; then
        order="all shadow chrome overlay layers effects edges fills images text world dots baseline"
    fi
    for arm in $order; do
        kill -0 "$meter" || exit
        run_arm "$round" "$arm" stock-pan-zoom || echo "Invalid: $round-$arm-stock-pan-zoom"
    done
    order="baseline effects images layers"
    if [ "$round" = 2 ]; then order="layers images effects baseline"; fi
    for arm in $order; do
        kill -0 "$meter" || exit
        run_arm "$round" "$arm" effects-pan-zoom || echo "Invalid: $round-$arm-effects-pan-zoom"
    done
done
kill -TERM "$meter"
wait "$meter"
trap - EXIT
python3 scripts/reduce-gpu-power.py "$out/pm.txt" "$out/times.txt" > "$out/power.jsonl"
tar -czf "$out.tgz" -C "$(dirname "$out")" "$(basename "$out")"
printf '%s\n' "$out.tgz"
)
```

`times.txt` records only active replay windows, not setup or cooldown. The
reducer averages samples whose end timestamps fall within each window, and
excludes runs marked `FAIL`. Use `--highest 10` to reproduce results-11's
statistic on the historical (setup-inclusive) timestamps, not as the default
for this batch. Stock has no images or CSS blur/backdrop, so the effects
fixture also gets matching baseline, effects, images and layers runs. Stock's
root shadows extend past their boxes and exclude those roots from the settled
frame texture caches; keep the stock layers arm as a control, not as evidence
that the caches are cheap. The effects fixture has clipped roots without root
shadows, so settled roots can qualify.

Send the archive including the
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
