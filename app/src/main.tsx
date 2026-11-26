import React from "react";
import ReactDOM from "react-dom/client";
import App from "./App";
import { NativeMenuBarApp } from "./components/shell/NativeMenuBarPopover";
import { AppErrorBoundary } from "./components/shell/AppErrorBoundary";
import { installGlobalErrorLogging, logAppError } from "./lib/diagnostics/appLogger";
import { initFontSizeSync } from "./core/fontScale";
import { initAppearanceSync } from "./core/appearance";
import { initGlobalInputDefaults } from "./core/inputDefaults";
import "./index.css";
import { useQio } from "./store/useQio";

// Dev-only handle for scripted walkthroughs of the prototype.
if (import.meta.env.DEV) (window as unknown as { __qio: typeof useQio }).__qio = useQio;

installGlobalErrorLogging();
initFontSizeSync();
initAppearanceSync();
initGlobalInputDefaults();

const isMenubarWindow =
  typeof window !== "undefined" &&
  new URLSearchParams(window.location.search).get("window") === "menubar";

ReactDOM.createRoot(document.getElementById("root")!, {
  onUncaughtError: (error, errorInfo) => {
    logAppError("react.uncaught", error, { componentStack: errorInfo.componentStack ?? "" });
  },
  onCaughtError: (error, errorInfo) => {
    logAppError("react.caught", error, { componentStack: errorInfo.componentStack ?? "" });
  },
}).render(
  <React.StrictMode>
    <AppErrorBoundary scope={isMenubarWindow ? "menubar" : "root"}>
      {isMenubarWindow ? <NativeMenuBarApp /> : <App />}
    </AppErrorBoundary>
  </React.StrictMode>,
);
