## 3. Behavior

### 3.1 Statuses

The rules are shared data in `shared/asvs.ts`, beside `shared/wcag.ts`: each ASVS 5.0 requirement with its id, level, title, the probes that give evidence for it (`applies`: `"any"` or `"retaskable"`), its intent and remediation (both go into the draft's prompt), or its assessor or not-applicable reason. The store and the app read them too; the agent reads them to know which probes to run and what to write up. The agent produces one status per probe, from the five below, and the store rolls them up into a requirement's status (the worst of its checks').

| Status | Means |
|---|---|
| `na` | Doesn't apply. Lowest, so it never makes a requirement worse, and never counted as met. |
| `met` | A probe found evidence that satisfies it. |
| `unknown` | No probe could tell (a TLS version Node's OpenSSL can't offer, a page that didn't answer). Shown as not checked, never met or not met. |
| `notMet` | A probe found it violated, or the required header missing. |
| `error` | The probe itself failed. A tool problem, logged, never a finding. |

### 3.2 The probes (`src/jobs/probes.rs`)

Plain HTTP requests and a TLS handshake, against the staging url, at most about 30 requests a run, spaced so retaskable.com's sign-in rate limit ([cloud.md](https://github.com/Retaskable/Retaskable.com/blob/main/docs/specs/cloud.md) section 7) never answers `429`. They read the page, a made-up path's `404`, and an API answer where the project has one (`/api/me` signed out, here).

| ASVS 5.0 | Level | Probe | Applies | Was (4.0.3) |
|---|---|---|---|---|
| 12.2.1 | 1 | A page's `http://` address redirects to `https://`. An API path isn't expected to redirect (4.1.2, Level 2, asks that it doesn't) | any | 9.1.1 |
| 12.1.1 | 1 | TLS 1.2 or 1.3 accepted, 1.0 and 1.1 refused (`unknown` where Node can't offer them) | any | 9.1.3 |
| 12.2.2 | 1 | The certificate is publicly trusted, and valid for more than 14 days | any | new |
| 3.4.1 | 1 | `Strict-Transport-Security` on every answer, `max-age` of at least a year (`includeSubDomains` is Level 2) | any | 14.4.5 |
| 4.1.1 | 1 | Every answer with a body has a `Content-Type` with a charset | any | 14.4.1 |
| 3.2.1 | 1 | API answers can't be rendered as a page: `Content-Disposition: attachment`, a CSP `sandbox`, or a `Sec-Fetch-*` check | retaskable | 14.4.2 |
| 3.4.2 | 1 | An `Origin: https://scan.invalid` request isn't echoed in `Access-Control-Allow-Origin`; `*` only on answers with nothing private | any | 14.5.3 |
| 3.3.1 | 1 | Every cookie is `Secure`, and named `__Host-` or `__Secure-` | any | 3.4.1 |
| 3.4.3 | 2 | A CSP with `object-src 'none'`, `base-uri 'none'` and scripts by nonce or hash | any | 14.4.3 |
| 3.4.4 | 2 | `X-Content-Type-Options: nosniff` on every answer | any | 14.4.4 |
| 3.4.5 | 2 | A `Referrer-Policy` that keeps the path from other sites | any | 14.4.6 |
| 3.4.6 | 2 | `frame-ancestors` in the CSP on every answer (`X-Frame-Options` alone doesn't count) | any | 14.4.7 |
| 3.3.2, 3.3.3, 3.3.4 | 2 | Cookies' `SameSite`, `__Host-` and `HttpOnly` | any | 3.4.3, 3.4.4, 3.4.2 |
| 16.5.1 | 2 | The `404` and the API's error answer hold no stack trace, file path or `at Object.` | any | 7.4.1 |
| 14.3.2 | 2 | `Cache-Control: no-store` on signed-in API answers (a test token, section 2) | any with a token | 8.2.1 |
| 3.4.8 | 3 | `Cross-Origin-Opener-Policy` on pages | any | new |
| 3.6.1 | 3 | Scripts and stylesheets from other sites carry `integrity` (read from the sweep's pages) | any | 14.2.3 |
| 13.4.6 | 3 | No version in `Server` or `X-Powered-By` | any | 14.3.3 |

**Outside ASVS**, kept as **Extra hardening** as the tab shows now: Trusted Types (`require-trusted-types-for`), `Permissions-Policy`, `/.well-known/security.txt` (RFC 9116, `Expires` in the future; ASVS's Appendix D recommends it but no requirement asks for it), and no location or notification prompt on load. ASVS 5.0 names none of them.

The other Level 1 requirements are marked **Needs an assessor** or **Not applicable** by the store from the shared rules; no probe runs for them. The probes are evidence for the requirements they name, not an audit.

#### 3.2.1 A run, as built

The probes are a `probes` job in a task the store sends ([pools.md](../pools.md) section 3f). The store owns the day, the hour, the lock, the limit on drafts and the write-up; the agent has no schedule, lock or draft of its own. Code: `src/jobs/probes.rs` (the run), `src/jobs/probes_checks.rs` (the checks), `src/jobs/probes_tls.rs` (the handshake), `src/jobs/scan.rs` and `src/jobs/inputs.rs` (the settings and the token). It is plain code: no session, no lane, no session slot, no Chrome.

- **Refusals**, the first that applies, in these words:

  | Case | Refusal |
  |---|---|
  | `scan.probes` is off | "The security probes aren't on for this project." |
  | No `deploy.staging.url` | "The probes need a staging url (deploy.staging.url) to run on." |
  | The url doesn't parse | "The probes can't run on the staging url <url>: it isn't a url." |
  | Its origin is production's | "The probes run only on staging, and the staging url is production's." |
  | The task names a `url` with another scheme, host or port | "The probes won't run: the task's url isn't this project's staging url." |

- **Pages**: `scan.pages`, else `lighthouse.pages`, else `/`; only the first 5 are read.
- **Requests**, in this order, 250 ms apart, 15 seconds each, no redirect followed: the pages, the made-up path `/retaskable-scan-not-found`, the CORS request with `Origin: https://scan.invalid` (`/api/me` on a `retaskable.com` host, else the first page), its `OPTIONS` preflight, `/api/me` as a page would ask for it (`retaskable.com` only), the first page over `http://`, `/.well-known/security.txt`, then up to 5 signed-in paths with the token. With one page on `retaskable.com` that is 7, and 12 with a token and 5 paths. Then three TLS handshakes: as usual, TLS 1.0 only, TLS 1.1 only. Only `GET` and `OPTIONS` are sent.
- **What answers count**: "every answer" is each answer that isn't a redirect (status 3xx). A request that gets no answer is left out, and a check with nothing to read is `unknown`. A check that panics is `error` and the others still run.
- **Per check**: 3.2.1 is met by `Content-Disposition: attachment`, a CSP `sandbox`, or the page-style request refused with 400, 403 or 406; off `retaskable.com` it is `unknown`. 4.1.1 asks a charset of `text/*` and XML types only. 3.6.1 reads the pages' own HTML, not the sweep's. The cookie checks are `unknown` when no cookie is set signed out.
- **TLS 1.0 and 1.1 can't be offered** by the agent's TLS library, so 12.1.1 is `unknown` on a healthy site and never `met`. It is still `notMet` if the usual handshake settles below TLS 1.2, and `error` if it fails.
- **The staging test token** is a saved secret on the computer, one per staging origin, named `SCAN_TOKEN_<HOST>` (the host upper-cased, other characters `_`, a port appended; `SCAN_TOKEN_STAGING_RETASKABLE_COM`), set on the settings page or with `retaskable secret set <NAME>`. It is read at the run and sent only as `Authorization: Bearer` on the `GET`s to `scan.signedInPaths` on that origin. On `retaskable.com` it is the value of a test account's session cookie and lasts as long as that session. `health.can` holds `scanToken` while the probes can run and the secret is set. 14.3.2 is `unknown` with no token, no paths, or no `2xx` answer (an expired token), and that last detail names each path and its status.

#### 3.2.2 Gaps in the run as built

Each is **[Proposal]**: not built, and the human's call.

- **[Proposal]** **A site that is down isn't a site with findings.** Today a `429` or `5xx` answer is read like any other, so a deploy in progress can report missing headers. An answer with status `429` or `500` and up is left out of every check. When no page answers below that, the task ends failed: "The probes couldn't read the staging site: <status>". Check: a fake site answering `503` everywhere gives no `notMet`.
- **[Proposal]** **Name the command that exists.** The 14.3.2 detail for a missing token still says `npm run scan-token`, which this agent doesn't have. It should say "needs a staging test token (retaskable secret set SCAN_TOKEN_<HOST>)", with the project's real name filled in. Check: the detail holds that name.
- **[Proposal]** **TLS 1.0 and 1.1 stay `unknown`.** Offering them would need a second TLS library for one check. The app should say "Not checked automatically" for 12.1.1.

### 3.3 The accessibility sweep (`src/jobs/a11y.rs`)

An `a11y` job in a task the store sends, run like the probes: no session, no lane. Code: `src/jobs/a11y.rs` (refusals and the result), `src/jobs/a11y_sweep.rs` (routes and passes), `src/jobs/a11y_judge.rs` (the checks' verdicts), `src/jobs/a11y_browser.rs` and `assets/a11y-browser.cjs` (a Node script driving Chrome).

- **Refusals**: as section 3.2.1's table, worded "The accessibility sweep …" ("The sweep won't run: …" for another url), plus "The accessibility sweep needs Chrome on this computer". After that one the agent stops reporting `chrome` for the project until it restarts.
- **What it needs**: Node on the computer, and `playwright-core` 1.63.0 and `axe-core` 4.10.3, from the Docker image (`RETASKABLE_A11Y_TOOLS`) or installed once, with no install scripts, into `a11y-tools/` in the data folder. Chrome is `CHROME_PATH` when set, else the installed Chrome, else Playwright's Chromium.
- **What it loads**: each of `scan.pages` (else `lighthouse.pages`, else `/`; all of them, signed out), and on a `retaskable.com` host every screen on the Sample as `/<screen>?sample`. The agent keeps that list itself (`SAMPLE_SCREENS`, `src/jobs/inputs.rs`, 19 screens copied from the app's tabs), so a new screen in the app is swept only once it is added there. A user's project gets signed-in screens only if its pages name them.
- **What runs where**, to keep it near a minute:
  - Phone size (390×844), light: all of axe-core's rules tagged `wcag2a`, `wcag2aa`, `wcag21a`, `wcag21aa` and `wcag22aa`.
  - Phone size, dark (`emulateMedia({ colorScheme: "dark" })`, and on retaskable.com the `scheme` pref in `retaskable.expo.ui`): `color-contrast` only, the rule a theme changes.
  - Desktop size (1440×900), light and dark: `color-contrast` and `target-size`; light only: the keyboard checks below (section 3.6.1 gives each of them its size and theme).
  - Axe's best-practice rules are reported apart, tagged as the Accessibility tab already tags them (`shared/wcag.ts`).
- **What axe can't check** (item scan-a11y-keyboard, written out in section 3.6), plain code in the same page:
  - **Keyboard** (2.1.1, 2.1.2): Tab up to 60 times, recording the focus order. Focus that stops moving, or cycles among a few elements, is a trap; an interactive element focus never reached is a finding.
  - **Focus visible** (2.4.7): each focused element's outline or shadow differs from its unfocused style.
  - **Focus not hidden** (2.4.11): the point under a focused element's centre is that element, not a sticky bar.
  - **Reflow** (1.4.10): at 320 px wide, nothing scrolls sideways.
  - **Text spacing** (1.4.12): with WCAG's spacing CSS added, no text is clipped.
  - **Page title** (2.4.2): each route has its own title.
- **Keys**: `a11y <route> <size> <theme> <rule id>`. Never a selector: react-native-web's class names change between builds. The store groups a rule that fails on many routes into one finding.
- **Its time** goes up with the run's result (`ms`). Over 2 minutes the result carries the note "The sweep took <n>s, over its 2-minute budget: it needs trimming". Nothing stops a long sweep; only a single browser call is cut off, at 180 seconds.
- **When it goes wrong**: a route that doesn't load, or a reflow, spacing or title read that fails, ends the whole sweep: "The accessibility sweep failed: <error>" (one line, 300 characters). A Tab walk that fails leaves only its four checks out for that route.
- **Stays manual**, as "Needs a person" (the store and app say so): screen-reader passes, whether labels and alt text make sense, error messages (3.3.x), meaning carried by colour alone, and the Expo Go app on phones, which a web scan doesn't touch.
- **The counted view is the store's to build** (2026-10-25, item `summaries-move-to-store`, [last-local-state.md](https://github.com/Retaskable/Retaskable.com/blob/main/docs/specs/last-local-state.md) section 3.4).

Gaps, each **[Proposal]**, not built and the human's call:

- **[Proposal]** **Wait for the screen before axe.** The axe passes read a page as soon as it has loaded, while the checks of section 3.6 wait for a quiet network and run the Sample's clock 3 seconds. The axe passes should wait the same way, or a Sample screen can be read before it is drawn. Check: a fixture that adds a low-contrast line after 1 second fails `color-contrast`.
- **[Proposal]** **One broken route doesn't lose the rest.** A route that fails, or answers `400` or above, is left out of every verdict, and the note says "<n> of <m> pages couldn't be read: <first route>". All failing ends the task failed. Check: one `500` route among three still gives two routes' results.
- **[Proposal]** **A hard limit.** No new route starts after 5 minutes; what ran is sent, `routes` counting only those, with the note "The sweep ran out of time after <n> of <m> pages". Check: a fake clock shows no route starting after the limit.

### 3.4 What goes up

- **One raw result a run**, sent with the task's end; the store keeps it, decides what is new, writes the draft and builds the views ([jobs-on-server](https://github.com/Retaskable/Retaskable.com/tree/main/docs/specs/jobs-on-server)). The agent keeps no record of findings.

  | Job | Fields |
  |---|---|
  | `probes` | `day`, `results` (each check's id and status), `ms`, `seen` (for each `notMet` only: the check's id and what it saw, 300 characters), `note?` (2,000 characters) |
  | `a11y` | `day`, `routes` (how many), `rules` and `checks` (each id's pass or fail per route), `ms`, `failures` (at most 120: `key`, `route`, `size`, `theme`, `ruleId`, and up to 5 `elements` of 120 characters), `note?` |

- **What that holds, plainly.** `seen` can name page paths, signed-in paths, cookie names and other sites' script addresses. `failures` holds route paths, and the names of elements as a screen reader would say them, which on a signed-in screen can be text from that screen. Neither holds the token, an answer's body or code. The store uses them for the write-up in the project's own Inbox.
- **[Proposal]** **Never public.** The store keeps `seen` and `failures` only as long as it needs them for the draft, and the public page shows statuses and counts alone. Use only made-up test data on staging.
- The projection to the public page, the Compliance tab (OWASP ASVS 5.0 Level 1: its 70 requirements, counts, Beyond Level 1, Extra hardening) and the Accessibility tab's criteria counting are the store's and the app's; the agent asks nothing of them. A WCAG criterion counts as checked automatically only when an axe rule or a check in section 3.3 covers it, from every route, size and theme the sweep loaded.

### 3.5 Run now (item chore-run-now)

- The app shows a **Run now** button beside each of Lighthouse, the probes and the sweep, when that chore is on and an agent that runs the project is online.
- **The press goes to the store, not to a computer.** retaskable.com answers `chore_run` itself; an agent that is pushed one refuses it ("retaskable.com answers this one itself; it doesn't take a computer.", `src/commands.rs`). A run asked for by hand arrives as the same task as a scheduled one, and the agent can't tell them apart. The agent needs no new code for this button.
- **The agent's side of what happens next** (as built): the task waits behind the project's other jobs, one at a time; it doesn't start while the project is paused or the agent is stopping; it is listed in `health.running` while it waits or runs; and it ends with the result, or a refusal or failure in the words of sections 3.2.1 and 3.3.
- **[Proposal]** What the person sees, for the store and the app to build:
  - the button reads **Running…** from the press until the run ends, including while it waits its turn;
  - the same kind can't be pressed again while it runs, or within 10 minutes of the last press: "It can run again from 14:12.";
  - a run by hand doesn't count as the day's scheduled run, and writes up only findings that are new;
  - a refusal or failure is shown under the button in the agent's own words.

### 3.6 The checks axe can't make, in detail (item scan-a11y-keyboard)

Section 3.3's six checks, written out so they can be built without guessing. **[Proposal]**, every line of this section. They run inside the sweep (`src/jobs/a11y_sweep.rs`), on its routes, after axe on each route, and add no chore, lock, config switch or command of their own: with `scan.a11y` off they don't run either.

#### 3.6.1 The code's shape

- **Two halves.** *Collectors* (`assets/a11y-browser.cjs`) are functions passed to Playwright's `page.evaluate`: they read the page and return plain data (numbers, roles, names, booleans), never a node or a selector. *Judges* are pure functions over that data (`src/jobs/a11y_judge.rs`: `judge_walk`, `judge_focus_styles`, `judge_obscured`, `judge_reflow`, `judge_spacing`, `judge_titles`) and return each check's pass or failures. The judges are tested with no browser, the collectors against fixture pages (section 3.6.9).
- **Check ids** fill the `<rule id>` slot of section 3.3's key, and each is mapped to its criterion in `shared/wcag.ts`'s `AUDIT_CRITERION` beside axe's rules, so the store counts them as it counts audits (`wcagResults`). The `scan-` prefix keeps them apart from axe's rule ids, none of which starts with it.

  | Check id | Criterion | Size and theme |
  |---|---|---|
  | `scan-keyboard-unreached` | 2.1.1 Keyboard (A) | desktop, light |
  | `scan-keyboard-trap` | 2.1.2 No Keyboard Trap (A) | desktop, light |
  | `scan-focus-visible` | 2.4.7 Focus Visible (AA) | desktop, light |
  | `scan-focus-not-hidden` | 2.4.11 Focus Not Obscured (Minimum) (AA) | desktop, light |
  | `scan-reflow` | 1.4.10 Reflow (AA) | 320×256, light |
  | `scan-text-spacing` | 1.4.12 Text Spacing (AA) | phone (390×844), light |
  | `scan-page-title` | 2.4.2 Page Titled (A) | desktop, light |

- **Light only**: a theme changes colours, not what takes focus, where things sit or what a page is called. Retaskable's focus ring is drawn from the theme's own tokens (`focusRing`, `app/src/ui/pointer.ts`), so one that's there in light is there in dark; whether it stands out enough is 2.4.13 (AAA), outside the target.
- **One walk serves four checks**: unreached, trap, focus visible and focus not hidden all read the same Tab walk (section 3.6.2), so each route is walked once.
- **In what goes up**, each check id is one `checks` entry in the raw result, with a pass or fail for each route that ran it; the store counts it passed only when all did. A check that ran on no route (each load failed, or no walk reached anything) is left out, so the criterion shows as not checked automatically rather than passed.

#### 3.6.2 The Tab walk

- **The start**: the route loaded as section 3.3 loads it (on the Sample, network idle, then the Sample's clock run 3 seconds), then focus put back on the document (`document.activeElement.blur()`).
- **Each press**: `page.keyboard.press("Tab")`, then time for the page to draw its focus state. The Sample's clock is Playwright's fake one, which holds animation frames too, so on the Sample the clock is run 50 ms (`page.clock.runFor(50)`) instead of waiting for frames; signed out, with the real clock, two animation frames are waited for. Then the collector records the focused element.
- **What's recorded**: a number the collector gives each element the first time it's focused (kept in a `WeakMap` in the page, so the same element always gets the same number and no two are confused), its role (`role`, else its tag), its accessible name (`aria-label`, else its text, trimmed to 60 characters), its box (`getBoundingClientRect`, after the browser has scrolled it into view), and its focused styles (section 3.6.3). Focus on `body`, or none, is recorded as "the page".
- **The end**, whichever comes first: focus back on the first element focused (a full round, which is how a page should behave); focus on the page after at least one element (it left for the browser's own controls, which is a full round too); or 60 presses (cut short, not a finding on its own: a Board with many cards has more than 60 stops).
- **Its cost**: about 30 ms a press, so under 2 seconds a route at 60 presses.

#### 3.6.3 Focus visible (2.4.7)

- **For each element the walk reached**, the collector reads its computed `outline-style`, `outline-width`, `outline-color`, `box-shadow`, `border-color` and `background-color` while focused, and again once it has lost focus to the next press (read in the next press's step, so the check adds no presses; the last element's unfocused styles are read after a final `blur()`).
- **It passes** when any of them differ. Retaskable's own components draw `focusRing`'s `box-shadow` (`buttons.tsx`, `menus.tsx`, `panels.tsx`) or change `borderColor` (inputs, `primitives.tsx`), and both count. A background change alone counts too: 2.4.7 asks for a visible indicator, not a particular one.
- **It fails** when nothing differs: typically a `Pressable` built outside `app/src/ui` with `outlineWidth: 0` and no ring of its own.
- **Not judged**: an element with a 0×0 box (focusable but not drawn; section 3.6.4 reports it).

#### 3.6.4 Keyboard: traps, and what Tab never reaches (2.1.1, 2.1.2)

- **A trap** is focus that stops moving, or goes round a few elements without returning to the first one or to the page: the same element on two presses in a row, or the last 10 presses visiting 3 or fewer elements, none of them the first. Before that's a finding the walk presses **Escape** once and Tab again; if focus then leaves the circle, it isn't a trap. This is for modals: react-native-web's `Modal` holds focus inside itself on purpose (`bellList.tsx`'s full-screen list says so), and Escape closing it is a way out WCAG accepts.
- **Unreached**: the collector lists the page's *candidates*, what a keyboard user must be able to reach: `a[href]`, `button`, `input`, `select`, `textarea`, `summary`, anything whose `role` is `button`, `link`, `checkbox`, `switch`, `radio`, `tab`, `menuitem`, `option` or `combobox`, and anything with a `tabindex` of 0 or more. Left out: anything disabled (`disabled`, `aria-disabled="true"`), hidden (`display: none`, `visibility: hidden`, a 0×0 box, `inert`, or inside `aria-hidden="true"`), and anything behind an open modal. A candidate the walk never focused fails, named by role and name: mostly a `Pressable` given `focusable={false}`, or a view with a role and a click handler but no tab stop.
- **A walk cut short at 60** judges only the candidates before the last element it reached, in document order, so a long Board isn't reported for the cards after the 60th.
- **Not walked**: Shift+Tab. A page reachable forwards is very rarely unreachable backwards, and it would double the walk.
- **Not claimed**: whether the order makes sense (2.4.3 Focus Order) needs a person, and stays "Needs a person" on the tab.

#### 3.6.5 Focus not hidden (2.4.11)

- **For each element the walk reached**, after the browser has scrolled it into view, the collector asks `document.elementFromPoint` at five points of its box: the centre, and 2 px in from each corner, each kept inside the viewport.
- **It fails** only when **none** of the five lands on the element or something inside it, since 2.4.11 at AA asks only that focus isn't *entirely* hidden. An element half under a bar passes here (that's 2.4.12, AAA). This replaces section 3.3's first draft, "the point under a focused element's centre".
- **What it's for**: `Pinned` (`app/src/ui/layout.tsx`) is sticky at the top or foot of the scrolling page on the web, so a header or the chat box can sit over the element the browser just scrolled to. The finding names the element and what covers it, by role and name ("button 'Retry', under region 'Chat'").
- **Not judged**: an element still outside the viewport after scrolling, and one with a 0×0 box.

#### 3.6.6 Reflow (1.4.10)

- **Each route** is loaded again in a 320×256 viewport (WCAG's measure for 1280 px at 400% zoom), in a page of its own so the walk's state doesn't carry over.
- **It fails** when the page itself scrolls sideways: `document.documentElement.scrollWidth` more than its `clientWidth` plus 1 (a pixel of rounding). The finding gives the width it needed ("needs 412 px at 320").
- **Allowed**: a scroller of its own inside the page (`overflow-x: auto` or `scroll` on an element that isn't the document) scrolling sideways, WCAG's exception for content that needs two dimensions (the Board's columns, a code block, a table). Only the document is judged.
- **Not judged**: the height. A page taller than 256 px scrolls down, as WCAG allows.

#### 3.6.7 Text spacing (1.4.12)

- **At phone size**, where text has least room, the collector notes every element whose own text overflows a box that hides it (`scrollWidth` or `scrollHeight` more than its client size plus 1, with `overflow` computed as `hidden` or `clip`). Then it adds WCAG's spacing as a style sheet, `* { line-height: 1.5 !important; letter-spacing: 0.12em !important; word-spacing: 0.16em !important }` and `p, [role="paragraph"] { margin-bottom: 2em !important }`, lets the page draw (the clock's 50 ms, or two frames) and looks again.
- **It fails** for an element that overflows now and didn't before: the spacing pushed its text out of a box that hides it.
- **Not a finding**: an element that already overflowed before (comparing the two is what makes it fair), and one truncated on purpose with `text-overflow: ellipsis` or `-webkit-line-clamp` (react-native-web's `numberOfLines`); whether its full text is shown somewhere is a person's call.
- **The finding** names up to 5 elements by role and name, and how many more.

#### 3.6.8 Page title (2.4.2)

- **Each route's** `document.title` is read after its load and the Sample's 3 seconds, since the app sets it in an effect (`useDocument`, `app/src/cloud/publicPages.tsx`).
- **A route fails** when its title is empty, or the same as another route's in the run ("each route has its own title"). Routes are compared by path with the query left out, so `/board?sample` and `/board` are one route.
- **One finding** for all the routes that share a title, listing them ("10 routes share the title Retaskable: /inbox, /board, …"), by section 3.3's rule that a failure on many routes is one finding.

#### 3.6.9 What a person sees, and the tests

- **In the Inbox**: these checks' failures join the sweep's in the store's one `[Scan]` draft, each with its criterion, its routes and, for the element checks, up to 5 elements by role and accessible name (never a selector, as section 3.3's keys). They go up in `failures` (section 3.4).
- **Time**: about 2 seconds a route for the walk and its four checks, and about 1 more each for reflow and text spacing, as first estimated. On this repo the routes are `scan.pages` and the 19 Sample screens, about 20, so about 80 seconds before axe; the whole sweep hasn't been measured against section 3.3's 2 minutes. If it runs over, the first trim is the walk's 60 presses, not a check.
- **Tests**: `src/jobs/a11y_judge/tests.rs` (the judges with plain data), `src/jobs/a11y_sweep/tests.rs` and `src/jobs/a11y/tests.rs` (the passes, keys and result with a fake browser), `src/jobs/a11y_browser/tests.rs` (the protocol) and `src/jobs/a11y_browser/smoke.rs` (the collectors against fixture pages in a real Chrome).
