// BoomiAvatar.tsx — the Boomi owl mascot as a reusable avatar.
// Static webp + animated mp4s live in `boom-desktop/public/`; Tauri/Vite
// serves `public/` at the root, hence the absolute srcs.
import { Component, useMemo, useState, type ReactNode } from "react";
import "./BoomiAvatar.css";

export type BoomiStatus = "idle" | "thinking" | "error" | "success" | "happy" | "talking" | "waving" | "sleeping";

interface BoomiAvatarProps {
  /** Pixel size of the (square) avatar. Defaults to 32. */
  size?: number;
  /** Visual status variant; defaults to "idle". */
  status?: BoomiStatus;
  /** When true, use animated video instead of static image. Defaults to true for idle/thinking. */
  animated?: boolean;
  alt?: string;
  className?: string;
}

/** Public-dir asset paths — keep in sync with boom-desktop/public/. */
export const BOOMI_MASCOT_SRC = "/boomi-mascot.webp";
/** Thinking animation variants — cycled randomly for variety. */
const BOOMI_THINKING_VIDEOS = [
  "/boomi-thinking.mp4",
  "/boomi-thinking-deep.mp4",
  "/boomi-thinking-curious.mp4",
  "/boomi-thinking-eureka.mp4",
  "/boomi-thinking-compute.mp4",
];
const BOOMI_VIDEOS: Record<string, string> = {
  idle: "/boomi-idle.mp4",
  happy: "/boomi-happy.mp4",
  talking: "/boomi-talking.mp4",
  waving: "/boomi-waving.mp4",
  sleeping: "/boomi-sleeping.mp4",
  // success maps to happy animation
  success: "/boomi-happy.mp4",
};

function MonogramFallback({
  size,
  alt,
  className = "",
}: {
  size: number;
  alt: string;
  className?: string;
}) {
  const initial = (alt.trim().charAt(0) || "B").toUpperCase();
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
 * (Bughunt 2026-11-05: a hooks-order crash in this component blanked
 * the entire UI when the mascot .mp4 assets failed to load.)
 */
class BoomiAvatarBoundary extends Component<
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

function BoomiAvatarInner({
  size = 32,
  status = "idle",
  animated = true,
  alt = "Boomi",
  className = "",
}: BoomiAvatarProps) {
  const cls = `boomi-avatar boomi-status-${status}${className ? ` ${className}` : ""}`;
  const style = { width: size, height: size };

  // ALL hooks run unconditionally, before any branching return —
  // the previous shape returned early on asset failure ahead of the
  // useMemo below, so the failure render ran fewer hooks than the
  // mount render and React threw #300, blanking the whole app.
  //
  // Failures are remembered PER SRC: a broken video degrades only
  // that video to the static image (and a new status's video still
  // gets its chance); a broken static image degrades to the
  // monogram disc instead of a broken-image icon.
  const [failedSrcs, setFailedSrcs] = useState<ReadonlySet<string>>(
    () => new Set(),
  );
  const markFailed = (src: string) =>
    setFailedSrcs((prev) => {
      if (prev.has(src)) return prev;
      const next = new Set(prev);
      next.add(src);
      return next;
    });

  // Animated video for lively states (like Muse's live avatar).
  // Thinking cycles through 5 variants for variety — picked ONCE per
  // mount via useMemo (never during render, which would reload the
  // video on every re-render and waste RAM on video decode).
  // Falls back to static image for error or when animated=false.
  const videoSrc: string | null = useMemo(() => {
    if (!animated) return null;
    if (status === "thinking") {
      const idx = Math.floor(Math.random() * BOOMI_THINKING_VIDEOS.length);
      return BOOMI_THINKING_VIDEOS[idx];
    }
    return BOOMI_VIDEOS[status] ?? null;
  }, [animated, status]);

  if (videoSrc && !failedSrcs.has(videoSrc)) {
    return (
      <video
        src={videoSrc}
        autoPlay
        loop
        muted
        playsInline
        preload="metadata"
        width={size}
        height={size}
        className={cls}
        style={{ ...style, objectFit: "cover", borderRadius: "50%" }}
        aria-label={alt}
        onError={() => markFailed(videoSrc)}
      />
    );
  }

  if (!failedSrcs.has(BOOMI_MASCOT_SRC)) {
    return (
      <img
        src={BOOMI_MASCOT_SRC}
        alt={alt}
        width={size}
        height={size}
        draggable={false}
        className={cls}
        style={style}
        onError={() => markFailed(BOOMI_MASCOT_SRC)}
      />
    );
  }

  return <MonogramFallback size={size} alt={alt} className={className} />;
}

export function BoomiAvatar(props: BoomiAvatarProps) {
  const { size = 32, alt = "Boomi", className = "" } = props;
  return (
    <BoomiAvatarBoundary
      fallback={<MonogramFallback size={size} alt={alt} className={className} />}
    >
      <BoomiAvatarInner {...props} />
    </BoomiAvatarBoundary>
  );
}
