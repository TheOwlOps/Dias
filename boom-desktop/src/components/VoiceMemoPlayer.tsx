// VoiceMemoPlayer.tsx — inline player for a voice-memo attachment:
// play/pause, a seekable progress bar with elapsed/total time, and a
// speed button cycling 0.5→0.75→1→1.25→1.5→2→0.5 (the GrokBot voice
// speed range), applied to the real <audio> element's playbackRate.
// Styles live in styles/grokchat.css (.gc-voice-player*).

import { useRef, useState } from "react";
import { Pause, Play } from "lucide-react";
import type { MessageAttachment } from "../lib/types";
import { useLanguage } from "../lib/language";

/** Playback speeds the speed button cycles through, in order. */
export const VOICE_MEMO_SPEEDS = [0.5, 0.75, 1, 1.25, 1.5, 2] as const;

const AUDIO_EXTENSIONS = /\.(webm|ogg|m4a|mp3|wav)$/i;

/**
 * Whether an attachment is audio: by mime (`audio/*`) or, when the
 * mime is missing/generic, by a known audio file extension on the
 * attachment name (or the tail of its data URL).
 */
export function isAudioAttachment(att: {
  name?: string;
  mime?: string;
  dataUrl?: string;
}): boolean {
  if (att.mime?.startsWith("audio/")) return true;
  if (att.name && AUDIO_EXTENSIONS.test(att.name)) return true;
  if (att.dataUrl && AUDIO_EXTENSIONS.test(att.dataUrl)) return true;
  return false;
}

/** m:ss clock; non-finite/negative values read as 0:00. */
export function formatMemoTime(seconds: number): string {
  const total =
    Number.isFinite(seconds) && seconds > 0 ? Math.floor(seconds) : 0;
  return `${Math.floor(total / 60)}:${String(total % 60).padStart(2, "0")}`;
}

export function VoiceMemoPlayer({
  attachment,
}: {
  attachment: MessageAttachment;
}) {
  const { t } = useLanguage();
  const audioRef = useRef<HTMLAudioElement | null>(null);
  const [playing, setPlaying] = useState(false);
  const [currentTime, setCurrentTime] = useState(0);
  const [duration, setDuration] = useState(0);
  const [speedIdx, setSpeedIdx] = useState(
    () => VOICE_MEMO_SPEEDS.indexOf(1),
  );
  const speed = VOICE_MEMO_SPEEDS[speedIdx];

  const toggle = () => {
    const audio = audioRef.current;
    if (!audio) return;
    if (playing) {
      audio.pause();
      setPlaying(false);
      return;
    }
    try {
      const played = audio.play() as unknown;
      if (
        played !== null &&
        typeof played === "object" &&
        "catch" in (played as Record<string, unknown>)
      ) {
        (played as Promise<void>).catch(() => setPlaying(false));
      }
      setPlaying(true);
    } catch {
      setPlaying(false);
    }
  };

  const cycleSpeed = () => {
    const next = (speedIdx + 1) % VOICE_MEMO_SPEEDS.length;
    setSpeedIdx(next);
    if (audioRef.current) {
      audioRef.current.playbackRate = VOICE_MEMO_SPEEDS[next];
    }
  };

  const seek = (value: number) => {
    const audio = audioRef.current;
    if (audio) audio.currentTime = value;
    setCurrentTime(value);
  };

  const playLabel = playing
    ? t("chat.voiceMemoPause")
    : t("chat.voiceMemoPlay");
  const speedLabel = t("chat.voiceMemoSpeed", { speed: String(speed) });

  return (
    <div className="gc-voice-player" data-voice-memo-player>
      <audio
        ref={audioRef}
        src={attachment.dataUrl}
        preload="metadata"
        onLoadedMetadata={(e) => {
          setDuration(e.currentTarget.duration || 0);
          // Re-apply the chosen speed: some engines reset
          // playbackRate when metadata (re)loads.
          e.currentTarget.playbackRate = speed;
        }}
        onTimeUpdate={(e) => setCurrentTime(e.currentTarget.currentTime)}
        onEnded={() => {
          setPlaying(false);
          setCurrentTime(0);
        }}
        onPause={() => setPlaying(false)}
        onPlay={() => setPlaying(true)}
      />
      <button
        type="button"
        className="gc-voice-player-btn"
        onClick={toggle}
        aria-label={playLabel}
        title={playLabel}
      >
        {playing ? (
          <Pause size={15} aria-hidden="true" />
        ) : (
          <Play size={15} aria-hidden="true" />
        )}
      </button>
      <input
        type="range"
        className="gc-voice-player-progress"
        min={0}
        max={duration || 0}
        step={0.1}
        value={Math.min(currentTime, duration || currentTime)}
        onChange={(e) => seek(Number(e.target.value))}
        aria-label={playLabel}
      />
      <span className="gc-voice-player-time">
        {formatMemoTime(currentTime)} / {formatMemoTime(duration)}
      </span>
      <button
        type="button"
        className="gc-voice-player-speed"
        onClick={cycleSpeed}
        aria-label={speedLabel}
        title={speedLabel}
      >
        {speed}×
      </button>
    </div>
  );
}
