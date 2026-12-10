---
name: regina-setup
description: Help install Regina Core and pair desktop or mobile clients over Tailscale, Headscale, or a private LAN. Use for first-time setup, listener configuration, pairing failures, or diagnosing the connection transport.
---

1. Identify the machine and account that own the terminals, the viewing devices, and which network they share. Desktop local use needs only the local core. Remote phone use needs a reachable direct listener.
2. Read the [Regina network guide](https://patcito.github.io/regina/docs/network/) for the chosen control plane. Start with `rgn server status --json`, `tailscale status` where applicable, and `rgn pair --dry-run` on the actual core host. Inspect the existing service and config ownership before making a change.
3. For an authorized remote setup, bind QUIC to the core's private address and scope network access to the intended devices. Preserve existing config and secret management. Optional direct TCP requires its own listener and firewall rule. Desktop SSH fallback is separate.
4. Keep the token and complete pairing URL or QR out of logs, chat and output. Have the user run `rgn pair` privately on the core host and scan it on the target device. Verify a reported certificate change with the administrator.
5. Verify an actual session. A successful tailnet ping proves peer reachability only. Check the listener and traffic on the intended port before claiming the connection uses QUIC. If the core is supervisor-managed, use its existing service manager for an authorized restart.

Use the [desktop guide](https://patcito.github.io/regina/docs/desktop/) or [mobile guide](https://patcito.github.io/regina/docs/mobile/) for the viewer side.
