import { detectSiteFromUrl } from "./lib/protocol.js";

function enableActionOpenSidePanel() {
  if (chrome.sidePanel?.setPanelBehavior) {
    chrome.sidePanel.setPanelBehavior({ openPanelOnActionClick: true }).catch(() => {});
  }
}

chrome.runtime.onInstalled.addListener(() => {
  enableActionOpenSidePanel();
});

chrome.runtime.onStartup.addListener(() => {
  enableActionOpenSidePanel();
});

enableActionOpenSidePanel();

function broadcastActiveTab(tab) {
  if (!tab?.id) return;
  const site = detectSiteFromUrl(tab.url);
  chrome.runtime
    .sendMessage({
      type: "QIOQIO_ACTIVE_TAB_CHANGED",
      tabId: tab.id,
      url: tab.url || "",
      site,
    })
    .catch(() => {});
}

chrome.tabs.onActivated.addListener(async ({ tabId }) => {
  try {
    const tab = await chrome.tabs.get(tabId);
    broadcastActiveTab(tab);
  } catch {
    // Ignore inaccessible tab states
  }
});

chrome.tabs.onUpdated.addListener((_tabId, changeInfo, tab) => {
  if (!tab?.active) return;
  if (changeInfo.url || changeInfo.status === "complete") {
    broadcastActiveTab(tab);
  }
});
