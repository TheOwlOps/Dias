// RogueView.tsx — one Rogue character on screen, driven by motion.
// Animated views mount the character player (rAF, respects
// prefers-reduced-motion); frozen views render one static frame
// for dense list tiles.

import { memo, useEffect, useRef } from "react";
import {
  createCharacterAvatar,
  renderCharacterSvg,
  type MotionId,
} from "./characters";

interface RogueViewProps {
  character: string;
  motion: MotionId;
  size: number;
  /** Phase offset so a roster never moves in lockstep. */
  offset?: number;
  /** Freeze on one calm frame instead of animating. */
  frozen?: boolean;
  name: string;
}

export const RogueView = memo(function RogueView({
  character,
  motion,
  size,
  offset = 0,
  frozen = false,
  name,
}: RogueViewProps) {
  const hostRef = useRef<HTMLSpanElement>(null);
  const handleRef = useRef<ReturnType<typeof createCharacterAvatar> | null>(null);

  useEffect(() => {
    const host = hostRef.current;
    if (!host) return;
    if (frozen) {
      host.innerHTML = renderCharacterSvg(character, motion, 0.9 + offset, {
        size,
        shadow: size >= 40,
      });
      return;
    }
    const handle = createCharacterAvatar(host, {
      character,
      motion,
      size,
      offset,
    });
    handleRef.current = handle;
    return () => {
      handle.destroy();
      handleRef.current = null;
    };
    // Mount once per character/size/frozen; motion changes go
    // through the effect below so the clock never restarts.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [character, size, frozen]);

  useEffect(() => {
    if (!frozen) handleRef.current?.setMotion(motion);
  }, [motion, frozen]);

  return (
    <span
      ref={hostRef}
      role="img"
      aria-label={name}
      style={{ display: "block", width: size, height: size, lineHeight: 0 }}
    />
  );
});
