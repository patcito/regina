# Regina changelog

## [0.1.31] - 2026-12-01

### New
- **Regina for macOS.** The Exact desktop app now has a macOS host.
- **First run imports your old desktop app.** Machines and settings from the previous desktop app are brought over on their own.
- **Settings and keys in files.** `settings.json` and `keys.json` configure the app, and there is a command palette.
- **Spaces and tabs.** The desktop app shows the host's spaces and tabs, as in 0.1.27.
- **Local host and ssh machines.** The app talks to the local core over its unix socket and reaches ssh machines with no configuration.

### Changed
- The Regina logo is in the header, and button text is centred. Empty states of the desktop split are centred.
- The old GPUI desktop app source is removed. The Exact app is the desktop app.
