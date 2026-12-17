// DiasiAvatar.tsx — Diasi, the Dias mascot: the red daruma from
// the Rogue cast, animated by status. No image/video assets —
// the character engine draws it, same as every bot avatar.
import { Component, type ReactNode } from "react";
import { RogueView } from "./rogue/RogueView";
import type { MotionId } from "./rogue/characters";

export type DiasiStatus = "idle" | "thinking" | "error" | "success" | "happy" | "talking" | "waving" | "sleeping";

/** Diasi wears Daruma Đỏ, the cast's signature character. */
export const DIASI_CHARACTER = "daruma-do";

const STATUS_MOTION: Record<DiasiStatus, MotionId> = {
  idle: "idle",
  thinking: "think",
  error: "dizzy",
  success: "celebrate",
  happy: "celebrate",
  talking: "bob",
  waving: "wave",
  sleeping: "sleep",
};

interface DiasiAvatarProps {
  /** Pixel size of the (square) avatar. Defaults to 32. */
  size?: number;
  /** Visual status variant; defaults to "idle". */
  status?: DiasiStatus;
  /** When false, render one frozen frame. Defaults to true. */
  animated?: boolean;
  alt?: string;
  className?: string;
}

function MonogramFallback({
  size,
  alt,
  className = "",
}: {
  size: number;
  alt: string;
  className?: string;
}) {
  const initial = (alt.trim().charAt(0) || "D").toUpperCase();
  return (
    <div
      className={`avatar-fallback${className ? ` ${className}` : ""}`}
      style={{ width: size, height: size, fontSize: Math.max(12, Math.round(size * 0.45)) }}
      aria-label={alt}
      role="img"
    >
      {initial}
    </div>
  );
}

/**
 * Error boundary owned by the avatar itself: this is a decorative
 * mascot, so ANY render failure inside it degrades to the static
 * monogram — it must never unmount the surrounding app tree.
 */
class DiasiAvatarBoundary extends Component<
  { fallback: ReactNode; children: ReactNode },
  { failed: boolean }
> {
  state = { failed: false };
  static getDerivedStateFromError(): { failed: boolean } {
    return { failed: true };
  }
  componentDidCatch(): void {
    /* decorative component — swallow; the fallback is the report */
  }
  render(): ReactNode {
    return this.state.failed ? this.props.fallback : this.props.children;
  }
}

export function DiasiAvatar({
  size = 32,
  status = "idle",
  animated = true,
  alt = "Diasi",
  className = "",
}: DiasiAvatarProps) {
  return (
    <DiasiAvatarBoundary
      fallback={<MonogramFallback size={size} alt={alt} className={className} />}
    >
      <span
        className={className}
        style={{ display: "inline-flex", width: size, height: size }}
        role="img"
        aria-label={alt}
      >
        <RogueView
          character={DIASI_CHARACTER}
          motion={STATUS_MOTION[status]}
          size={size}
          frozen={!animated}
          name={alt}
        />
      </span>
    </DiasiAvatarBoundary>
  );
}
