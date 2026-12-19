import type { RemoteMuxClientMsg, RemoteMuxServerMsg } from "@qioqio/protocol";
import type {
  RtcIceServerInit,
  RtcTransportPath,
  WebRtcAdapter,
  WebRtcPeerHandle,
} from "../adapters/types.js";

export interface RelayRtcUpgradeDeps {
  adapter: WebRtcAdapter;
  sendSignal: (msg: RemoteMuxClientMsg) => Promise<boolean>;
  onEncryptedFrame: (envelopeJson: unknown) => Promise<void>;
  onPathChange: (path: RtcTransportPath | "wss_relay") => void;
}

/**
 * Manages optional background WebRTC DataChannel NAT hole-punching (`STUN` / `coturn TURNS`)
 * over the authenticated E2EE Relay signaling channel. Fails silent and falls back to WSS.
 */
export class RelayRtcUpgrade {
  private readonly deps: RelayRtcUpgradeDeps;
  private peer: WebRtcPeerHandle | null = null;
  private started = false;

  constructor(deps: RelayRtcUpgradeDeps) {
    this.deps = deps;
  }

  async start(iceServers: RtcIceServerInit[]): Promise<void> {
    if (this.started) return;
    this.started = true;
    try {
      const peer = this.deps.adapter.createPeer(iceServers, {
        onIceCandidate: (cand) => {
          void this.deps.sendSignal({
            type: "rtc_ice_candidate",
            candidate: cand.candidate,
            sdp_mid: cand.sdp_mid ?? null,
            sdp_mline_index: cand.sdp_mline_index ?? null,
          });
        },
        onOpen: (path) => {
          this.deps.onPathChange(path);
        },
        onMessage: (text) => {
          try {
            const parsed: unknown = JSON.parse(text);
            void this.deps.onEncryptedFrame(parsed);
          } catch {
            // Ignore malformed DataChannel frame.
          }
        },
        onClose: () => {
          this.deps.onPathChange("wss_relay");
        },
      });
      this.peer = peer;
      const offerSdp = await peer.createOffer();
      await this.deps.sendSignal({
        type: "rtc_offer",
        req_id: "rtc-upgrade-1",
        sdp: offerSdp,
      });
    } catch {
      this.close();
    }
  }

  async handleSignal(msg: RemoteMuxServerMsg): Promise<boolean> {
    if (msg.type === "rtc_answer") {
      if (this.peer) {
        try {
          await this.peer.applyAnswer(msg.sdp);
        } catch {
          this.close();
        }
      }
      return true;
    }
    if (msg.type === "rtc_ice_candidate") {
      if (this.peer) {
        try {
          await this.peer.addIceCandidate({
            candidate: msg.candidate,
            sdp_mid: msg.sdp_mid ?? null,
            sdp_mline_index: msg.sdp_mline_index ?? null,
          });
        } catch {
          // Ignore invalid remote ICE candidate.
        }
      }
      return true;
    }
    return false;
  }

  trySendEncrypted(envelopeJson: string): boolean {
    if (!this.peer || !this.peer.isOpen()) return false;
    return this.peer.send(envelopeJson);
  }

  close(): void {
    this.started = false;
    if (this.peer) {
      try {
        this.peer.close();
      } catch {
        // Ignore close errors.
      }
      this.peer = null;
    }
    this.deps.onPathChange("wss_relay");
  }
}
