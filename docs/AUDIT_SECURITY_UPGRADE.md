# Audit hardening upgrade notes

- **Browser extension:** re-pair after upgrading. The extension receives a separate,
  origin-bound credential restricted to its existing browser integration routes.
  Re-pairing rotates that extension's credential; credentials also expire and do
  not survive a daemon restart. Rotate any old Gateway admin credential that was
  previously shared with the extension, using the administrator's normal
  credential rotation process. This code change does not rotate deployed credentials.
- **Remote Hub:** the server itself is plaintext and now accepts only loopback
  bindings. For remote use, terminate authenticated encryption at a trusted
  reverse proxy or use a secured tunnel forwarding to loopback. Do not expose
  the raw LAN listener.
- **Schedules:** upgrade Desktop and the daemon together. New claims carry an
  active run ID; missing or obsolete receipts are rejected. Storage writes must
  succeed before a claim is returned, and unreadable on-disk schedule data is
  not overwritten. The run ID change does not redefine the Desktop's pre-existing
  distinction between dispatch acknowledgments and final turn completion.
- **Desktop storage:** when workspace history cannot be opened or loaded, the
  app identifies recovery mode and blocks new sends instead of pretending the
  original workspace is empty and writable.
