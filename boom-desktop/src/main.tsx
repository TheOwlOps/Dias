import React from "react";
import ReactDOM from "react-dom/client";
import App from "./App";

// Apply the saved theme before first paint. SettingsPage applies it only
// when the settings UI mounts, so a saved light theme used to stay dark
// on cold start until the user opened Settings.
try {
  const savedTheme: unknown = JSON.parse(window.localStorage.getItem("boom.theme") ?? "null");
  // Dark obsidian is the default Grok-style look; only an explicitly saved
  // "light" choice switches to the light theme.
  if (savedTheme === "light") {
    document.documentElement.classList.add("light");
    document.documentElement.dataset.theme = "light";
  } else {
    document.documentElement.classList.remove("light");
    document.documentElement.dataset.theme = "dark";
  }
} catch {
  /* invalid stored value — default dark obsidian theme applies */
  document.documentElement.classList.remove("light");
  document.documentElement.dataset.theme = "dark";
}
// Order matters: design tokens first, then shared animation vocabulary,
// then semantic component styles (which reference both).
import "./tokens/theme.css";
import "./tokens/animations.css";
import "./tokens/components.css";
// Micro-interactions: additive press/hover/entrance polish that
// intentionally overrides the base transitions above.
import "./styles/micro-interactions.css";
// Loading skeletons: shimmer keyframes for skeleton placeholders.
import "./styles/loading.css";
// Fine polish: scrollbars, selection, tooltip base (theme-aware).
import "./styles/polish.css";
// Accessibility: focus rings, skip link, reduced-motion guard.
import "./styles/accessibility.css";
// Responsive polish: additive media queries that override the
// above (plus Tailwind utilities) only below their breakpoints.
import "./styles/responsive.css";
// Frosted-material showcase layer (sidebar / chat header /
// composer materials over the ambient window wash): imported last
// so its materials win their ties against the base sheets.
import "./styles/macos.css";

ReactDOM.createRoot(document.getElementById("root")!).render(
  <React.StrictMode>
    <App />
  </React.StrictMode>,
);
