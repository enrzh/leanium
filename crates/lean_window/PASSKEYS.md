# WebAuthn on macOS

The window offers macOS passkeys on macOS 13.5 or later for same-origin
HTTPS requests in regular windows. Distribution requires a valid signed
browser build provisioned by Apple for
`com.apple.developer.web-browser.public-key-credential`. This change grants
no rights. The ad hoc app continues to use USB.

Choose Passkey in the browser sheet to authorize the browser on first use.
Only after authorization does AuthenticationServices handle registration or
sign-in. It controls the configured password providers and nearby-device UI.
No credentials are stored by Leanium. Cancelling ends the request.

- Platform registration needs ES256 among the offered algorithms. Explicit
  platform requests exclude hybrid and USB. Cross-platform registration
  uses USB because the platform API cannot require a remote device.
- Hybrid is offered for unrestricted registration and assertions with no
  transport hints or a candidate allowing hybrid. macOS decides what appears.
- Private windows, local-only runs, cross-origin frames, unavailable systems
  and denied access keep USB only. Platform-only requests then fail closed.
- Before first authorization, capability probes return false for platform
  passkeys, user verification and hybrid transport. Probes cannot trigger
  authorization. Sites that require a positive probe before making a request
  may therefore never show the first-use choice.
- On macOS 13.5 through 26.1, authorized requests can use passkeys and
  hybrid transport, but the browser cannot confirm device configuration.
  `isUserVerifyingPlatformAuthenticatorAvailable()` stays false until the
  macOS 26.2+ API confirms it. Conditional mediation remains unsupported.
- Changes to the JS prelude require refreshing both V8 snapshots for release.
  Stale snapshots are rejected by the source fingerprint.
