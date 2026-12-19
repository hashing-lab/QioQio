import type {
  HttpRequestInit,
  HttpResponse,
  SocketHandle,
  TransportAdapter,
} from "@qioqio/client-core";

export function createBrowserTransport(): TransportAdapter {
  return {
    connectSocket(url: string): SocketHandle {
      const ws = new WebSocket(url);
      const handle: SocketHandle = {
        get readyState() {
          return ws.readyState;
        },
        send(data: string) {
          ws.send(data);
        },
        close(code?: number, reason?: string) {
          ws.close(code, reason);
        },
        onopen: null,
        onmessage: null,
        onerror: null,
        onclose: null,
      };

      ws.onopen = () => {
        handle.onopen?.();
      };
      ws.onmessage = (event) => {
        handle.onmessage?.({ data: String(event.data ?? "") });
      };
      ws.onerror = (event) => {
        handle.onerror?.(event);
      };
      ws.onclose = (event) => {
        handle.onclose?.({ code: event.code, reason: event.reason });
      };

      return handle;
    },

    async fetchHttp(url: string, init?: HttpRequestInit): Promise<HttpResponse> {
      const response = await fetch(url, {
        method: init?.method ?? "GET",
        headers: init?.headers,
        body: init?.body,
      });
      return {
        status: response.status,
        ok: response.ok,
        json: () => response.json(),
        text: () => response.text(),
      };
    },
  };
}
