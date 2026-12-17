# Trill Web

Keep the browser and Android WebView on the same interface. Reuse shared
components, styles and branding assets.

If Oli asks for interactive testing, use an isolated development instance with
`--web-dir web` as described in [DEVELOPING.md](../DEVELOPING.md#development).
Reload after edits. Save the release build for deployment.

Run `node --check web/app.js` when that file changes. Oli tests the UI.
Do not take screenshots unless Oli explicitly asks for them.
