# QioQio Desktop UI polish

## Design and implementation

GPUI Kit Design Guides define how the workstation should behave. The pinned GPUI Kit 0.11.0 supplies native components, rendering, layout and tests. Impeccable is a second-pass reviewer of rendered work, not a source of framework requirements or a competing visual direction.

- The conversation is the primary work surface. Process disclosures and their expanded text use the conversation body token. Color, indentation and spacing carry hierarchy. Only the first collapsed group of successful steps gets the completion label; stopped and unconfirmed steps do not read as success.
- Time and auxiliary actions no longer compete with messages. Copy, fork and undo retain their identifiers and handlers. Actions reveal on pointer hover and keyboard focus and retain descriptive names. The model identity sits at the response edge; the existing metadata tooltip remains available.
- Shortcut cues are held-state UI: the workspace and command palette show primary chords with Command on macOS or Control elsewhere, and the composer reveals navigation cues only with a modifier. Window deactivation clears visible cues. Action tooltips keep plain names so an already-visible tooltip cannot retain a stale shortcut. Bindings are unchanged.
- Quick Search fits compact windows without clipping the card. Only results scroll, the highlighted row stays in view when navigating with the keyboard, and changing the query returns to the first result. A second-pass critique of Cream and Midnight led to using the existing active-row token for stronger keyboard feedback, rather than adding custom chrome.
- Settings sidebar entries use native GPUI Kit buttons. After filtering the navigation, Tab moves to a visible result and Enter opens it; mouse behavior, the selected-page marker, and status badges are unchanged. The secondary visual review checked the focus outline in Cream/English and Midnight/Chinese without adding a custom focus treatment.
- A gap of fifteen minutes or a local date change separates two timestamped user messages. Existing time-only rows still show their original clock value; they do not imply missing dates. The persisted field is still a string. Only newly submitted user messages are written with a date and UTC offset.
- The composer, thread selection and checkpoint rows use quieter boundaries. The composer has a palette-driven focus border; checkpoint controls wrap rather than force a horizontal overrun. Settings use smaller page insets in narrow windows.
- Light, Night and Signature (Cream, Midnight and Follow System) keep their existing identities. Only the muted foreground token changes. The lowest contrast ratio for that token on sampled primary surfaces is 4.65:1 (Cream), 4.74:1 (Light), 4.78:1 (Midnight) and 5.81:1 (Night). These are token/surface checks, not an app-wide accessibility certification.

## Second-pass review

From rendered comparisons, prioritize the narrow checkpoint row and low-contrast auxiliary text. Do not adopt new decoration, a new theme family, alternate layout scaffolding, or a web styling layer. Leave destructive confirmations, run state, approvals, shortcuts, model routing, storage schema and PTY behavior intact.

Verify with the desktop executable in a disposable Linux Wayland session and with the native GPUI interaction and offscreen GPU screenshot harness. The screenshot cases cover the chat in multiple themes, expanded tool details, narrow layout, and English settings at 20 px. These are not macOS release/package validation or live-provider validation.
