import type { AudioBenchmark } from "@on-air/api-types";

export const CAPTURE_BUFFER_OPTIONS = [0, 500, 1000, 2000] as const;
export const MAX_CAPTURE_BUFFER_MS = 10_000;
export const validCaptureBuffer = (ms: number) =>
  Number.isInteger(ms) && ms >= 1 && ms <= MAX_CAPTURE_BUFFER_MS;
export const captureBufferLabel = (ms: number) => (ms === 0 ? "Default (500 ms)" : `${ms} ms`);

export function audioBenchmarkSummary(report: AudioBenchmark): string {
  const capacity = `DSP capacity at ${report.input_hz / 1000} → ${report.output_hz / 1000} kHz: Recommended: ${report.recommended_buffer_ms} ms for DSP headroom only. Pipeline p95 ${report.pipeline_p95_ms.toFixed(1)} ms; scheduling p95 ${report.scheduler_p95_ms.toFixed(1)} ms. Includes 3× observed timing margin plus one audio quantum.`;
  const paths = report.live_paths ?? [];
  if (paths.length === 0)
    return `${capacity} No active capture was observed: this is a DSP-only check, not a playback test.`;
  return [
    capacity,
    ...paths.map((path) => {
      const pcmRate = path.duration_ms
        ? Math.round((path.pcm_frames * 1000) / path.duration_ms)
        : 0;
      const issues = path.issues.length
        ? path.issues.join("; ")
        : "No interruption observed during this window";
      return `${path.input} → ${path.output ?? "no output"} (${(path.duration_ms / 1000).toFixed(1)} s): PCM ${pcmRate} frames/s; longest delivery gap ${path.max_gap_ms.toFixed(0)} ms; radio drops ${path.stream_lagged_chunks}; ${issues}.`;
    }),
    "Receiver buffering, acoustic delay and audible quality are not measured.",
  ].join("\n");
}

export const AUDIO_CHECK_DESCRIPTION =
  "Run while audio is playing under your usual workload. Observes each active audio path for at least 5 seconds, alongside a separate DSP capacity probe. Reports PCM delivery gaps, radio-reader drops and output failures. DSP headroom alone cannot diagnose a network or authorization failure. Larger buffers add delay; actual sizes depend on the driver.";
export const AUDIO_CHECK_OVER_BUDGET =
  "Measured stalls exceed the available buffer budget. Reduce load or sample rate and run the check again.";
