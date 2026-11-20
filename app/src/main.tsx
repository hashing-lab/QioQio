import React from "react";
import ReactDOM from "react-dom/client";
import App from "./App";
import "./index.css";
import { useQio } from "./store/useQio";

// Dev-only handle for scripted walkthroughs of the prototype.
if (import.meta.env.DEV) (window as unknown as { __qio: typeof useQio }).__qio = useQio;

ReactDOM.createRoot(document.getElementById("root")!).render(
  <React.StrictMode>
    <App />
  </React.StrictMode>,
);
