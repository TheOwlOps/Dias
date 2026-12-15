import { useEffect, useRef, useState } from "react";

/**
 * Rotating composer placeholder with a fade transition.
 *
 * Cycles through `ideas` every few seconds while `active` (input empty and
 * not sending). The returned `fading` flag drives the `.ph-fade` class on
 * the textarea, which fades the `::placeholder` out before the text swaps
 * and back in after — a cheap, layout-free ambient animation for the idle
 * composer.
 */
export function useRotatingPlaceholder(
  ideas: string[],
  active: boolean,
  intervalMs = 4200,
): { text: string; fading: boolean } {
  const [index, setIndex] = useState(0);
  const [fading, setFading] = useState(false);
  const timer = useRef<number | null>(null);

  // Reset to the first idea when (re)activated.
  useEffect(() => {
    if (active) setIndex(0);
  }, [active]);

  useEffect(() => {
    if (!active || ideas.length < 2) return;
    timer.current = window.setInterval(() => {
      setFading(true);
      window.setTimeout(() => {
        setIndex((i) => (i + 1) % ideas.length);
        setFading(false);
      }, 230);
    }, intervalMs);
    return () => {
      if (timer.current !== null) window.clearInterval(timer.current);
    };
  }, [active, ideas.length, intervalMs]);

  return { text: ideas[index] ?? "", fading };
}
