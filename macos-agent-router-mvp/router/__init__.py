"""macOS LLM Router — system-proxy entry, endpoint registry, bypass and launch.

This package is intentionally standard-library only so it can run both inside
mitmproxy's embedded Python and as a standalone control/frontend process.
"""

from __future__ import annotations

__version__ = "0.2.0"
