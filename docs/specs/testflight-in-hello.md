# The TestFlight checklist goes to the app — Spec

Status: v0.1, 2026-12-31. Backlog: `testflight-setup-in-app` (Retaskable.com `docs/specs/testflight-setup-in-app.md`). Extends [testflight-setup-card.md](testflight-setup-card.md).

Theme: Product direction

Kind: change

## 1. Decisions

- **[Decided]** (the human, 2026-12-31: set up TestFlight from the app's settings) On a Mac, the hello's `computer` carries `testflight: { ready, summary, lines: [{ ok, text, fix? }] }`, the same lines and summary as `GET /api/testflight`, without the per-project part. It is sent with the rest of the computer's settings, so it needs no write to the store. A computer that is not a Mac sends none.
- **[Decided]** The probe (`xcodebuild -version`, `security find-identity`) is kept for a minute (`HelloSettings::testflight`), so a busy hello does not run the tools each time, and an Xcode installed a moment ago still shows.
