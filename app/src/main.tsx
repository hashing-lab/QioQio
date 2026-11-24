import React from "react";
import ReactDOM from "react-dom/client";
import App from "./App";
import { NativeMenuBarApp } from "./components/shell/NativeMenuBarPopover";
import "./index.css";
import { useQio } from "./store/useQio";

// Dev-only handle for scripted walkthroughs of the prototype.
if (import.meta.env.DEV) (window as unknown as { __qio: typeof useQio }).__qio = useQio;

const isMenubarWindow =
  typeof window !== "undefined" &&
  new URLSearchParams(window.location.search).get("window") === "menubar";

ReactDOM.createRoot(document.getElementById("root")!).render(
  <React.StrictMode>
    {isMenubarWindow ? <NativeMenuBarApp /> : <App />}
  </React.StrictMode>,
);
