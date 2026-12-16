export const B5_HZ = 987.77;

const E6_HZ = 1318.51;

function strike(
  audio: BaseAudioContext,
  frequency: number,
  at: number,
  peak: number,
  decay: number,
  signal?: AbortSignal,
): void {
  const oscillator = audio.createOscillator();
  const envelope = audio.createGain();

  oscillator.type = "sine";
  oscillator.frequency.value = frequency;
  envelope.gain.setValueAtTime(0.0001, at);
  envelope.gain.exponentialRampToValueAtTime(peak, at + 0.006);
  envelope.gain.exponentialRampToValueAtTime(0.0001, at + decay);
  oscillator.connect(envelope);
  envelope.connect(audio.destination);
  signal?.addEventListener("abort", () => envelope.disconnect(), { once: true });
  oscillator.start(at);
  oscillator.stop(at + decay + 0.02);
}

/** The two-note chime at `gain` (0–1) of its full level; exponential ramps can't start from 0. */
export function chime(audio: BaseAudioContext, at: number, gain = 1, signal?: AbortSignal): void {
  if (gain <= 0 || signal?.aborted) {
    return;
  }

  strike(audio, B5_HZ, at, 0.09 * gain, 0.5, signal);
  strike(audio, B5_HZ * 2, at, 0.012 * gain, 0.18, signal);
  strike(audio, E6_HZ, at + 0.09, 0.08 * gain, 0.6, signal);
  strike(audio, E6_HZ * 2, at + 0.09, 0.01 * gain, 0.2, signal);
}
