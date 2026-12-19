import { QioClient, type SlashCommandDef } from "@qioqio/client-core";
import { createBrowserCrypto } from "./browserCrypto";
import { createBrowserNotifications } from "./browserNotifications";
import { createBrowserStorage } from "./browserStorage";
import { createBrowserTransport } from "./browserTransport";
import { createBrowserWebRtc } from "./browserWebRtc";

export const DEFAULT_SLASH_COMMANDS: readonly SlashCommandDef[] = [
  { name: "plan", description: "Switch thread to Plan mode or draft a plan" },
  { name: "compact", description: "Compact thread context history" },
  { name: "model", description: "Switch active model" },
  { name: "scenario", description: "Switch active scenario profile" },
  { name: "review", description: "Ask assistant to review recent diffs" },
  { name: "test", description: "Ask assistant to run project tests" },
];

export function createBrowserQioClient(): QioClient {
  let clientRef: QioClient | null = null;
  const client = new QioClient({
    transport: createBrowserTransport(),
    crypto: createBrowserCrypto(),
    storage: createBrowserStorage(),
    webrtc: createBrowserWebRtc(),
    notifications: createBrowserNotifications((threadId) => {
      void clientRef?.selectThread(threadId);
    }),
  });
  clientRef = client;
  return client;
}
