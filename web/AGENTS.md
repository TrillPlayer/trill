# Trill Web

Keep the browser and Android WebView on the same interface. Reuse shared
components, styles and branding assets.

If the user asks for interactive testing, use an isolated development instance with
`--web-dir web` as described in [DEVELOPING.md](../DEVELOPING.md#development).
Reload after edits. Save the release build for deployment.

Run `node --check web/app.js` when that file changes. The user tests the UI.
Do not take screenshots unless the user explicitly asks for them.
