/**
 * Hand-off channel for MCP install reviews that originate OUTSIDE the
 * Marketplace (today: boom:// deeplinks handled in App.tsx). The producer
 * queues a finished import preview; the Marketplace drains the queue
 * when it mounts and whenever a new preview is queued while it is open,
 * turning each previewed server into a mandatory review modal — the
 * same path a paste-import takes. Module-level state is the app's
 * existing pattern for cross-component signals (cf. the
 * "boom:open-settings" window event in App.tsx).
 */
import type { McpImportPreview } from './types';

const queue: McpImportPreview[] = [];
const listeners = new Set<() => void>();

/** Queue an import preview for review and notify any mounted consumer. */
export function queueMcpReview(preview: McpImportPreview): void {
  queue.push(preview);
  for (const fn of listeners) fn();
}

/** Take all queued previews (FIFO), emptying the queue. */
export function drainMcpReviews(): McpImportPreview[] {
  return queue.splice(0, queue.length);
}

/** Subscribe to "a review was queued" notifications. Returns unsubscribe. */
export function subscribeMcpReviews(fn: () => void): () => void {
  listeners.add(fn);
  return () => {
    listeners.delete(fn);
  };
}
