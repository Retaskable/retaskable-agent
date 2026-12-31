# The settings page says whether this Mac can build for TestFlight — Spec

Status: v0.1, 2026-12-31. Backlog: `testflight-setup-card`. Builds on the Retaskable.com spec `testflight-auto.md` (its **[Proposal]** "Set up this Mac") and [agent-settings.md](agent-settings.md).

Theme: Product direction

Kind: change

## 1. What it is

**[Decided]** (the human, 2026-12-31: "how do I set up the ability to deploy to testflight? I don't see it anywhere, please fix that") A TestFlight build already goes out by itself when a Mac that can build is asked to (`release.testflight`, on unless saved off). Nothing on this computer's settings page said whether it can, so a Mac that could not build looked the same as one that could. The **Releasing** card now has a **TestFlight** part (a Mac only) that lists what a build needs, ticks each, and says what to do about the ones missing.

## 2. Decided

- **[Decided]** A new `GET /api/testflight` (signed in, read only) answers `{ mac, ready, lines: [{ ok, text, fix? }], projects: [{ id, ready, why? }] }`.
- **[Decided]** The lines, in order: **This is a Mac**; **Xcode is installed** (`xcodebuild -version` answers; fix "Install Xcode from the App Store, open it once and accept the licence."); **Signed in to Apple for signing** (a code-signing identity "Apple Distribution" is in the keychain; not blocking, since the first build creates it: its fix is "Open Xcode > Settings > Accounts, add your Apple ID, and choose your team."); **Each project's iOS app** (`app/ios/Retaskable.xcodeproj` and `app/scripts/testflight-ios.sh` are in its checkout, the existing `setup_refusal`).
- **[Decided]** `ready` is true when it is a Mac, Xcode answers and at least one project has its iOS app and the TestFlight setting on. The card's sentence: "Ready: a build starts by itself once the website is live." or "Not ready yet: " and the first missing thing.
- **[Decided]** A Windows or Linux computer does not show the part at all.
- **[Decided]** The pure part (`testflight::card::card`) takes facts (is a Mac, Xcode's answer, whether the identity is there, each project's refusal and setting) so it is tested with no Xcode; the probe runs `xcodebuild -version` and `security find-identity` with a 10-second limit.
- **[Decided]** No switch is added here: the setting stays `release.testflight` in `config.json`, on by default.

## 3. Not built here

An on/off switch on the page; checking App Store Connect's own sign-in (the script uploads with Xcode's account).
