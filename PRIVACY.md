# Privacy

TGWS Rust listens locally by default. Telegram explicitly sends proxy connections to the address and secret the user selects. The service uses the connection initialization to choose a data-center route and forwards encrypted Telegram traffic. Permitted routes can include a direct endpoint, the selected Cloudflare service, a configured Worker or the existing direct TCP fallback. Network operators and the chosen intermediary can observe transport metadata.

Automatic mode prioritizes verified TLS and permits fallback over WS on port 80 or ordinary TCP. Those paths do not apply outer TLS. MTProto encryption remains in use. TLS-only mode excludes both paths. Tests of route availability can include small, unauthenticated protocol requests.

Developer mode enables a bounded, in-memory event journal for route types, stages, timings, and service state. Turning developer mode off clears the journal. Support reports include app and Android versions, ABI and coarse settings. Clipboard actions are user initiated. Review anything copied before sharing it.

The MTProto proxy link contains a secret. The app keeps settings in private storage and excludes private data from Android backup and device transfer. First-party route hints use a short-lived network token in the private no-backup directory. They expire after 12 hours.

Optional Telegram calls use a separate VPN service and a TURN provider chosen by the user. The app stores personal profiles encrypted with keys protected by Android Keystore. Connection tests and credential requests contact the selected provider. The provider can observe connection metadata. The main proxy never enables this service on boot. Installing an update over the existing app preserves the profiles. Uninstalling the app or clearing its storage removes the local profiles.

With automatic update checks enabled, TGWS requests public release information from the project's GitHub API repository, normally every 12 hours. GitHub receives the network address of the connection and the app version sent in the user agent. No profile, token or Telegram account identifier is sent to GitHub. A manual check is available in Information. Opening a release takes the user to GitHub. The app does not download and install updates silently.

The call VPN is limited to one installed official Telegram client and selected IPv4 networks. TURN forwarding accepts eligible UDP packets. The filter cannot determine whether a human conversation is active. Relay control traffic and other matching Telegram datagrams can therefore count toward the provider's usage. The main proxy session counter is independent of TURN accounting. Turn off the call route when you no longer need it.

The app has no automatic crash-report uploader.
