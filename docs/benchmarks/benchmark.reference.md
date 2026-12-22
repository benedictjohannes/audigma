# audigma — Benchmark Measurements

> **Generated:** `2026-12-22 19:45:20Z`  
> **Evaluated on:** `AMD Ryzen AI 7 350 w/ Radeon 860M (x86_64)` running `CachyOS (Linux 7.3.10-1-cachyos)`  
> **Rust compiler:** `rustc 1.100.0 (0ef1bc386 2026-11-09)`  
> **Hardware FTZ/DAZ:** `Active (hardware-verified)`  
> **Harness:** `crates/audigma-measurements` (`measure_harness`), analysed by `tools/benchmark/benchmark.py`  
> **Tag:** `reference` (Official Reference Baseline)  
> **Benchmark placement:** `cpu [0], highest_perf 208` (measured `2026-12-22 19:45:20Z`)  
> **DSP Quality Report:** [../measurements/README.md](../measurements/README.md)

## What the numbers show

- CPU throughput and real-time deadline budget.
- Pinned like a runtime DSP worker (`cpu [0], highest_perf 208`, normal scheduling class).
- Each configuration runs 20,000 timed blocks; p99.9 is the 20th-worst block.
- Every measurement runs on a single core: the full pipeline in stereo, the modulator benchmark on one channel.

The benchmark excludes processing outside the DSP audio pipeline, such as:
- Worker hand-off between threads.
- DoP packing and sample format conversion.
- Audio I/O and transport overhead.

## The Target Headroom: Stereo on One Core

Most listening is stereo, so the target is defined for stereo on one core, which the [full pipeline benchmarks](#full-pipeline-benchmarks) measure directly:

> **at least 2x real-time headroom** with a **p99.9 block time of at most 70% of the deadline budget**.

In runtime, audigma can utilize multiple DSP workers, where channels run in parallel on separate cores. As such, the single-core measurement represents the conservative worst case for stereo.

---

## Modulator Benchmarks

This section shows the modulator-only benchmark: the half-band cascade (`HalfBandCascade`, driven directly), followed by the CRFB delta-sigma modulator, measured on one channel with a synthetic tone. It tracks the speed of the kernels between versions and has no goal of its own: stereo on one core costs less than twice these times, because a worker modulates two channels as a pair.

The modulator applies only to DSD output and constitutes the heaviest stage of the DSP chain; it excludes DSD input decimation and rational sample rate conversion.

- **Benchmark Parameters:**
  - *Tile Size:* Blocks of 256 baseband frames (5.805 ms audio duration at 44.1 kHz), matching the production tile.
  - *Subtiles:* Executed in the worker's cache-sized subtiles (256 frames at DSD64, 128 at DSD128, 64 at DSD256, 32 at DSD512).
  - *Block Budget:* Audio duration of the tile.

### 5th-Order

| Target Rate | Filter | Audio Block Time (us) | Avg Latency (us) | p99.9 Latency (us) | p99.9 Budget Used | Throughput (x Real-Time) |
|---|---|---:|---:|---:|---:|---:|
| `DSD64` | apodization off | 5805.0 | 122.3 | 191.1 | **3.3%** | **47.46x** |
| `DSD64` | apodization 20000 | 5805.0 | 124.9 | 182.8 | **3.1%** | **46.44x** |
| `DSD128` | apodization off | 5805.0 | 242.2 | 316.6 | **5.5%** | **23.97x** |
| `DSD128` | apodization 20000 | 5805.0 | 244.9 | 333.0 | **5.7%** | **23.70x** |
| `DSD256` | apodization off | 5805.0 | 482.5 | 609.3 | **10.5%** | **12.03x** |
| `DSD256` | apodization 20000 | 5805.0 | 485.7 | 607.1 | **10.5%** | **11.95x** |
| `DSD512` | apodization off | 5805.0 | 964.7 | 1133.2 | **19.5%** | **6.02x** |
| `DSD512` | apodization 20000 | 5805.0 | 968.1 | 1130.8 | **19.5%** | **6.00x** |

### 7th-Order

| Target Rate | Filter | Audio Block Time (us) | Avg Latency (us) | p99.9 Latency (us) | p99.9 Budget Used | Throughput (x Real-Time) |
|---|---|---:|---:|---:|---:|---:|
| `DSD64` | apodization off | 5805.0 | 124.3 | 194.9 | **3.4%** | **46.67x** |
| `DSD64` | apodization 20000 | 5805.0 | 127.0 | 205.5 | **3.5%** | **45.69x** |
| `DSD128` | apodization off | 5805.0 | 246.4 | 339.6 | **5.8%** | **23.55x** |
| `DSD128` | apodization 20000 | 5805.0 | 248.8 | 353.6 | **6.1%** | **23.32x** |
| `DSD256` | apodization off | 5805.0 | 489.9 | 646.5 | **11.1%** | **11.85x** |
| `DSD256` | apodization 20000 | 5805.0 | 493.2 | 646.0 | **11.1%** | **11.77x** |
| `DSD512` | apodization off | 5805.0 | 980.0 | 1309.3 | **22.6%** | **5.92x** |
| `DSD512` | apodization 20000 | 5805.0 | 981.8 | 1266.9 | **21.8%** | **5.91x** |

---

## Full Pipeline Benchmarks

This section shows the production worker benchmark as executed by `audigma run` on a single calling thread (stereo, no worker hand-off), with a different tone on each channel, using blocks of 256 baseband frames matching the live loop.

Per audio block, the pipeline executes the following stages:
- **DSD Unpack & Decimation:** Raw DSD decoded to its intermediate PCM rate (176.4 kHz for DSD64). *Decimation is not applied for PCM input.*
- **Rational SRC:** Sample rate conversion applied when rate families differ or the intermediate rate differs from the target (e.g., 44.1 kHz or DSD64 to PCM 384 kHz, or 96 kHz to DSD256).
- **Half-Band Cascade:** Multi-stage upsampling cascade.
- **Modulator:** CRFB delta-sigma modulator for DSD output. *Modulator is not applied for PCM output.*

The two tables below evaluate the lightest and heaviest combinations of the pipeline:
- Each cell shows **p99.9 budget used / throughput (x real-time)**.
- A trailing **✗** marks a cell that misses the goal (>= 2x, <= 70%).

### Linear Phase, Apodization Off, (DSD output) 5th-Order Modulator

| Input | Block Budget (us) | PCM 384 kHz | DSD256 | DSD512 |
|---|---:|---:|---:|---:|
| PCM 44.1 kHz | 5805.0 | **1.1% / 293.70x** | **15.0% / 8.14x** | **29.0% / 4.09x** |
| PCM 96 kHz | 2666.7 | **0.7% / 564.08x** | **17.0% / 7.76x** | **31.9% / 3.98x** |
| DSD64 | 1451.2 | **4.6% / 52.99x** | **19.5% / 7.55x** | **33.4% / 3.93x** |

### Minimum Phase, Apodization 20kHz, (DSD output) 7th-Order Modulator

| Input | Block Budget (us) | PCM 384 kHz | DSD256 | DSD512 |
|---|---:|---:|---:|---:|
| PCM 44.1 kHz | 5805.0 | **1.1% / 236.51x** | **17.3% / 7.25x** | **35.1% / 3.66x** |
| PCM 96 kHz | 2666.7 | **1.4% / 407.56x** | **19.5% / 6.90x** | **34.9% / 3.57x** |
| DSD64 | 1451.2 | **4.9% / 50.40x** | **22.7% / 6.64x** | **37.9% / 3.51x** |
