/**
 * Notification + sound utility for Dias.
 *
 * Reads user preferences from localStorage:
 * - `dias.notifications`: show a notification when the bot finishes a task
 * - `dias.sound`: play a cute sound with notifications
 */

const LS_NOTIFICATIONS = "dias.notifications";
const LS_SOUND = "dias.sound";

let audio: HTMLAudioElement | null = null;

function getAudio(): HTMLAudioElement | null {
  if (typeof Audio === "undefined") return null;
  if (!audio) {
    audio = new Audio("/sounds/notification.wav");
    audio.preload = "auto";
  }
  return audio;
}

/** Play the cute notification sound (if the user enabled sound). */
export function playNotificationSound(): void {
  try {
    if (localStorage.getItem(LS_SOUND) !== "true") return;
    const a = getAudio();
    if (!a) return;
    a.currentTime = 0;
    void a.play().catch(() => {
      // Autoplay policies may block sound before user interaction — ignore.
    });
  } catch {
    // localStorage unavailable (SSR) — ignore.
  }
}

/**
 * Notify the user that the bot finished a task.
 * Shows a browser notification (if permitted + enabled) and plays the sound.
 */
export function notifyTaskComplete(title: string, body?: string): void {
  try {
    if (localStorage.getItem(LS_NOTIFICATIONS) !== "true") return;
    playNotificationSound();
    if (typeof Notification !== "undefined" && Notification.permission === "granted") {
      new Notification(title, { body });
    }
  } catch {
    // Ignore — notifications are best-effort.
  }
}


