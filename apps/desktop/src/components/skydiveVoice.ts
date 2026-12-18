import { fetchSpeechStatus, transcribeClip } from "../lib/speech";

// Keep mic frames out of React; only completed phrases become turns.
export function listenLive(
  language: string, meter: HTMLElement, interrupt: () => void,
  submit: (text: string) => void, fallback: () => void, fail: (error: unknown) => void,
) {
  let closed = false;
  let stream: MediaStream | undefined;
  let context: AudioContext | undefined;
  let timer: number | undefined;
  let recorder: MediaRecorder | undefined;
  const stop = () => {
    closed = true;
    clearInterval(timer);
    stream?.getTracks().forEach(track => track.stop());
    if (context?.state !== 'closed') void context?.close();
  };
  const error = (e: unknown) => {
    if (closed) return;
    stop();
    fail(e);
  };
  async function start() {
    const { stt } = await fetchSpeechStatus(true);
    if (closed) return;
    const local = stt?.available && stt.engine === "whisper";
    stream = await navigator.mediaDevices.getUserMedia({
      audio: { echoCancellation: true, noiseSuppression: true, autoGainControl: true },
    });
    if (closed) return stop();
    stream.getAudioTracks()[0].onended = () => error(Error("Microphone disconnected"));
    context = new AudioContext();
    const analyser = context.createAnalyser();
    context.createMediaStreamSource(stream).connect(analyser);
    await context.resume();
    if (closed) return;
    const samples = new Float32Array(analyser.fftSize);
    let start = performance.now(), last = start, voiced = 0, speaking = false;
    let generation = 0;
    const levels = new Float32Array(meter.children.length);
    if (local) {
      const mic = recorder = new MediaRecorder(stream);
      mic.onerror = error;
      mic.ondataavailable = ({ data }) => {
        if (closed) return;
        const send = speaking;
        const id = generation;
        speaking = false;
        voiced = 0;
        start = performance.now();
        mic.start();
        if (send && data.size) {
          void transcribeClip(data, language, "whisper").then(({ text }) => {
            if (!closed && id === generation && text.trim()) submit(text.trim());
          }).catch(error);
        }
      };
      mic.start();
    } else fallback();
    if (closed) return;
    timer = window.setInterval(() => {
      analyser.getFloatTimeDomainData(samples);
      const rms = Math.sqrt(samples.reduce((sum, x) => sum + x*x, 0) / samples.length);
      levels.copyWithin(0, 1);
      levels[levels.length - 1] = Math.min(1, 0.12 + rms * 9);
      levels.forEach((level, i) => {
        (meter.children[i] as HTMLElement).style.transform = "scaleY(" + (level || 0.12) + ")";
      });
      const now = performance.now();
      if (rms > 0.018) {
        last = now;
        if (++voiced === 4) {
          speaking = true;
          generation++;
          interrupt();
        }
      } else if (!speaking) voiced = 0;
      if (recorder?.state === "recording" &&
          (now - start > 15000 || (speaking ? now - last > 520 : !voiced && now - start > 4000))) {
        recorder.stop();
      }
      if (!local && speaking && now - last > 520) {
        speaking = false;
        voiced = 0;
      }
    }, 40);
  }
  void start().catch(error);
  return { stop };
}
