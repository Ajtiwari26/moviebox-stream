import { StrictMode } from "react";
import { createRoot } from "react-dom/client";
import "./index.css";
import App from "./App";

function isDevSwOptedIn(): boolean {
  try {
    return localStorage.getItem("enable_dev_sw") === "1";
  } catch {
    return false;
  }
}

const isSupportedOrigin =
  location.protocol === "https:" ||
  location.hostname === "localhost" ||
  location.hostname === "127.0.0.1";

if (
  "serviceWorker" in navigator &&
  isSupportedOrigin &&
  (import.meta.env.PROD || isDevSwOptedIn())
) {
  window.addEventListener("load", () => {
    navigator.serviceWorker.register("/sw.js").catch((err) => {
      console.warn("Service worker registration failed:", err);
    });
  });
}

createRoot(document.getElementById("root")!).render(
  <StrictMode>
    <App />
  </StrictMode>,
);
