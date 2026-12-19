import type {
  RtcCandidatePayload,
  RtcIceServerInit,
  RtcTransportPath,
  WebRtcAdapter,
  WebRtcPeerCallbacks,
  WebRtcPeerHandle,
} from "@qioqio/client-core";

async function detectTransportPath(pc: RTCPeerConnection): Promise<RtcTransportPath> {
  try {
    const stats = await pc.getStats();
    let localCandidateId: string | null = null;
    let remoteCandidateId: string | null = null;
    stats.forEach((report) => {
      if (report.type === "transport" && typeof report.selectedCandidatePairId === "string") {
        const pair = stats.get(report.selectedCandidatePairId) as
          | { localCandidateId?: string; remoteCandidateId?: string }
          | undefined;
        if (pair?.localCandidateId) localCandidateId = pair.localCandidateId;
        if (pair?.remoteCandidateId) remoteCandidateId = pair.remoteCandidateId;
      } else if (
        !localCandidateId &&
        report.type === "candidate-pair" &&
        (report as { state?: string; nominated?: boolean }).state === "succeeded" &&
        (report as { nominated?: boolean }).nominated
      ) {
        const pair = report as { localCandidateId?: string; remoteCandidateId?: string };
        if (pair.localCandidateId) localCandidateId = pair.localCandidateId;
        if (pair.remoteCandidateId) remoteCandidateId = pair.remoteCandidateId;
      }
    });
    for (const cid of [localCandidateId, remoteCandidateId]) {
      if (!cid) continue;
      const cand = stats.get(cid) as { candidateType?: string } | undefined;
      if (cand?.candidateType === "relay") return "turn_relay";
    }
  } catch {
    // Ignore browser stats restrictions.
  }
  return "p2p_stun";
}

export function createBrowserWebRtc(): WebRtcAdapter | undefined {
  if (typeof RTCPeerConnection === "undefined") {
    return undefined;
  }

  return {
    createPeer(iceServers: RtcIceServerInit[], callbacks: WebRtcPeerCallbacks): WebRtcPeerHandle {
      const normalized: RTCIceServer[] = iceServers
        .filter((s) => s.urls.length > 0)
        .map((s) => ({
          urls: s.urls,
          ...(s.username ? { username: s.username } : {}),
          ...(s.credential ? { credential: s.credential } : {}),
        }));

      const pc = new RTCPeerConnection({ iceServers: normalized });
      const dc = pc.createDataChannel("qioqio-e2ee", { ordered: true });
      let closed = false;

      pc.onicecandidate = (ev) => {
        if (closed || !ev.candidate || !ev.candidate.candidate) return;
        callbacks.onIceCandidate({
          candidate: ev.candidate.candidate,
          sdp_mid: ev.candidate.sdpMid,
          sdp_mline_index: ev.candidate.sdpMLineIndex,
        });
      };

      pc.onconnectionstatechange = () => {
        if (closed) return;
        if (
          pc.connectionState === "failed" ||
          pc.connectionState === "disconnected" ||
          pc.connectionState === "closed"
        ) {
          callbacks.onClose();
        }
      };

      dc.onopen = () => {
        if (closed) return;
        void detectTransportPath(pc).then((path) => {
          if (!closed && dc.readyState === "open") {
            callbacks.onOpen(path);
          }
        });
      };

      dc.onmessage = (ev) => {
        if (closed || typeof ev.data !== "string") return;
        callbacks.onMessage(ev.data);
      };

      dc.onclose = () => {
        if (!closed) callbacks.onClose();
      };

      return {
        async createOffer(): Promise<string> {
          const offer = await pc.createOffer();
          await pc.setLocalDescription(offer);
          return offer.sdp ?? "";
        },
        async applyAnswer(sdp: string): Promise<void> {
          await pc.setRemoteDescription({ type: "answer", sdp });
        },
        async addIceCandidate(cand: RtcCandidatePayload): Promise<void> {
          if (!cand.candidate) return;
          await pc.addIceCandidate({
            candidate: cand.candidate,
            sdpMid: cand.sdp_mid ?? undefined,
            sdpMLineIndex: cand.sdp_mline_index ?? undefined,
          });
        },
        isOpen(): boolean {
          return !closed && dc.readyState === "open";
        },
        send(data: string): boolean {
          if (closed || dc.readyState !== "open") return false;
          try {
            dc.send(data);
            return true;
          } catch {
            return false;
          }
        },
        close(): void {
          if (closed) return;
          closed = true;
          try {
            dc.close();
          } catch {
            // Ignore close errors.
          }
          try {
            pc.close();
          } catch {
            // Ignore close errors.
          }
        },
      };
    },
  };
}
