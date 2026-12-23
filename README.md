<p align="center"><img src="docs/logo.png" alt="Tingskriver" width="96"></p>

# Tingskriver

## Dansk

Tingskriver optager og transskriberer møder på din Windows-computer, og alt kører lokalt. Mødeindhold forlader kun maskinen, hvis du selv vælger en ekstern AI-tjeneste eller godkender aflevering til et mål, du har sat op. Programmet er lavet til danske brugere, er gratis og open source, og der er ingen Pro-version eller betalingsmur.

Projektside: <https://tingskriver.mahoje.dk>

I Tauri-appen kan du importere `.vtt`- og `.srt`-filer fra sidemenuen eller ved at trække dem ind. Mødet gemmes uden lyd, med talernavne i transskriptet. "Lav referat igen" bruger det gemte transskript med talernavne og den valgte udbyder.

Godkendte referater kan afleveres til en mappe, webhook eller et SSH-mål.
Opsætning, privatliv, kø og API er beskrevet i [afleveringsvejledningen](docs/delivery.md).

![Mødeside i lyst udseende](docs/screenshots/moedeside-lys.png)

| | |
|---|---|
| ![Optagelse i gang](docs/screenshots/optagelse-i-gang-lys.png) | ![Mødeside i mørkt udseende](docs/screenshots/moedeside-moerk.png) |
| ![Indstillinger](docs/screenshots/indstillinger-lys.png) | ![Opsætning](docs/screenshots/onboarding-model-lys.png) |

Skærmbillederne er taget med mock-data af `frontend/scripts/screenshots.cjs`.

### Installation

1. Hent installationsfilen (`.exe`) fra [den seneste udgivelse](https://github.com/mahope/tingskriver/releases/latest).
2. Kør filen. Installationsfilen er ikke signeret, så Windows SmartScreen viser en advarsel. Vælg "Flere oplysninger" og derefter "Kør alligevel".
3. Programmet søger selv efter nye versioner på GitHub og spørger, før det henter noget. Se [Opdateringer](#opdateringer).

### Opdateringer

Når der er en ny version, får du besked i appen, der kommer en prik ved **Indstillinger**, og menuen ved uret viser den. Du kan også selv trykke på **Søg efter opdateringer** i **Om Tingskriver**, under **Indstillinger → Generelt → Opdateringer** eller i menuen ved uret.

1. Vinduet viser den nye version, størrelsen og ændringerne. Tryk på **Hent og installér**. Du kan arbejde videre, mens den hentes.
2. Vælg **Genstart nu**, eller **Genstart senere**. Venter du, installeres opdateringen, næste gang Tingskriver starter.

Tingskriver genstarter aldrig, mens du optager eller dikterer, eller mens en optagelse gøres færdig. Trykker du på **Genstart nu** imens, venter opdateringen, og du bliver spurgt igen bagefter. Går noget galt, står årsagen i vinduet, og den version, du har, virker som før.

Under **Indstillinger → Generelt → Opdateringer** kan du slå den automatiske søgning fra, vælge hvor ofte der søges (ved hver start, dagligt eller ugentligt), og skifte mellem **Stabil** og **Beta**. Slået fra søger Tingskriver kun, når du selv trykker på knappen. Der sendes ingen oplysninger om dig eller dine møder, se [privatlivspolitikken](PRIVACY_POLICY.md).

Tingskriver understøtter kun Windows 11 (x64). Udgivelserne indeholder ikke macOS- eller Linux-versioner, selvom koden fra det oprindelige projekt stadig ligger i repoet.

### Diktering

Hold `Ctrl+Win`, tal, og slip. Teksten bliver renskrevet og skrevet ind dér, hvor markøren står, i alle programmer. To hurtige tryk dikterer håndfrit, til du trykker igen. En lille pille nederst på skærmen viser lydniveauet og "Skriver …", og den tager aldrig fokus fra det program, du skriver i. Genvejen kan ændres under Indstillinger → Diktering.

- **Tale til tekst:** Med en Syv.ai-nøgle bruges Syv.ai (dansk). Fejler Syv.ai, eller svarer den ikke inden for 2 sekunder, bruges den lokale Parakeet-model automatisk. Uden nøgle bruges kun den lokale model.
- **Renskrivning:** øh og altså fjernes, og du kan sige 38 tegn, fx "punktum", "komma", "bindestreg", "skråstreg", "parentes start", "anførselstegn", "snabel-a" og "ny linje", også med Windows' ord som "linjeskift". "Skriv ordet komma" giver ordet i stedet for tegnet. Sætninger får stort begyndelsesbogstav. Polering med en sprogmodel kan slås til, men er slået fra som standard, og der oversættes aldrig.
- **Tal og adresser:** "tretten hundrede og halvtreds" bliver 1.350, "den tredje november" bliver 3. november, "klokken fjorten tredive" bliver kl. 14.30, "tolv procent" bliver 12 % og "fem tusind kroner" bliver 5.000 kr. Uger, telefon- og CVR-numre skrives også på dansk. "anna snabel-a eksempel punktum dk" bliver anna@eksempel.dk. Begge dele kan slås fra og er altid slået fra i Kode/rå.
- **Stemmekommandoer:** "slet det" fjerner den senest indsatte tekst og "vælg det" markerer den, men kun hvis feltet stadig har fokus. "Stop diktering" sidst i en diktering bliver ikke skrevet med. Håndfri diktering stopper stadig først, når du trykker på genvejen.
- **Tilstande:** Standard, Formel (Outlook, Spark), Chat (Slack, Teams, Discord) og Kode/rå (VS Code, terminaler) vælges efter programmet eller vinduets titel. I Chat sender "send" sidst i beskeden teksten med Enter. Tilstande kan eksporteres og importeres som JSON.
- **Ordbog og snippets:** Egne ord og navne staves rigtigt, og en talt udløser som "mit CVR" kan indsætte en fast tekst. Ord mærket "engelsk" står altid med engelsk stavning.
- **Indsættelse:** Teksten indsættes via udklipsholderen og `Ctrl+V`, og din udklipsholder sættes tilbage bagefter. Kan udklipsholderen ikke bruges, eller kan `Ctrl+V` ikke sendes, skrives teksten tegn for tegn i stedet. Felter, der selv afviser indsæt, får ingen tekst, men den kan kopieres fra historikken, hvis den er slået til. Under en mødeoptagelse er mødets mikrofonspor stille, mens du dikterer, så dikteringen ikke kommer med i mødet.
- **Mikrofon og lyd:** Diktering kan bruge en anden mikrofon og kanal end Windows' standard (møder er uændrede). Pillen vises først, når mikrofonen leverer lyd, og kommer der ingen lyd inden for 1 sekund, får du besked. "Hold mikrofonen åben" gør starten hurtigere, men Windows viser så mikrofonindikatoren hele tiden. Et kort bip ved start og stop kan slås til (fra som standard).
- **Tekst:** "Saml gentagelser" gør "nej nej nej" til "nej" (to ens ord bevares), og en valgfri tekst-hook sender den færdige tekst til et script, du selv har lagt i mappen `dictation_hooks` ([detaljer](docs/dictation-text.md#text-hook)).
- **Historik:** De seneste 500 dikteringer står på siden "Diktering" med svartid og program og kan kopieres igen. Lyden gemmes i 24 timer. Begge dele kan slås fra.

**Privatliv:** Med Syv.ai sendes kun lydoptagelsen af det, du dikterer, sammen med ordene i din ordbog som stikord. Uden nøgle, eller med "Kun lokal model", forlader intet computeren. Nøglen gemmes i Windows Legitimationsstyring, ikke i Tingskrivers filer. Genvejen bruger én tastaturhook, der kun holder øje med genvejens taster. Tastetryk gemmes eller logges aldrig. Diktering skriver ikke i adgangskodefelter eller skrivebeskyttede felter: teksten indsættes ikke, pillen forklarer hvorfor, og tekst fra et adgangskodefelt gemmes aldrig i historikken ([felterne](docs/dictation-fields.md)). Programmer, der kører som administrator, kan ikke modtage tekst fra Tingskriver (Windows' UIPI), så kør ikke Tingskriver som administrator.

| | |
|---|---|
| ![Diktering](docs/screenshots/diktering-lys.png) | ![Indstillinger for diktering](docs/screenshots/indstillinger-diktering-moerk.png) |

![Pillen under diktering](docs/screenshots/diktering-pille.png)

### Sammenlign udbydere

GPUI-appens side **Måling** kan importere cirka 60 sekunders WAV-lyd og sammenligne valgte modeller på dansk WER, ordfejl, svartid og din egen timepris. Intet er valgt på forhånd. Manglende nøgler og lokale modeller springes over, og måletallene gemmes lokalt uden lyd eller facit. Se [vejledningen](docs/measurement.md).

### Skift af mikrofon og mute

Under en optagelse følger Tingskriver Windows' standardenheder. Optagelsen skifter kun mikrofon, når den aktive mikrofon reelt fejler:

- enheden fjernes eller deaktiveres (fx headsettet tages ud eller Bluetooth falder ud),
- Windows vælger en anden standardenhed,
- lydstrømmen melder en fejl (fx `AUDCLNT_E_DEVICE_INVALIDATED`),
- lydstrømmen leverer slet ingen lyd-frames i 2 sekunder.

Mute skifter aldrig mikrofon. Det gælder både mute-knappen på headsettet, mute i Windows og lav lydstyrke: en muted mikrofon leverer stadig frames, bare med stilhed, og optagelsen bliver på den. Loggen skriver én linje med "silent frames ignored", hver gang en stille periode begynder, og "delivers sound again", når der er lyd igen. Når headsettet kommer igen efter en reel fejl, skifter optagelsen tilbage til det.

### Om projektet

Tingskriver er en fork af [Meetily](https://github.com/Zackriya-Solutions/meetily) fra Zackriya Solutions (MIT-licens). Tingskriver har ingen tilknytning til Zackriya Solutions og er hverken godkendt eller sponsoreret af dem. Se [NOTICE.md](NOTICE.md), [LICENSE.md](LICENSE.md) og [THIRD_PARTY_LICENSES.md](THIRD_PARTY_LICENSES.md) for licenser og tredjepartskomponenter, herunder FFmpeg (GPL-3.0).

<!-- ydeevne:start -->
### Ydeevne

Baseline: **ikke målt endnu**.

| Måling | Budget (foreslået) | Baseline |
|---|---:|---:|
| diktering_log_p50_15s_ms | 1500 ms | ikke målt |
| efter_ws_total_mb | 200 MB | ikke målt |
| optagelse_to_spor_ws_total_mb | 400 MB | ikke målt |
| tastetryk_til_optagelse_ms | 150 ms | ikke målt |
| tomgang_cpu_pct | 1 % | ikke målt |

Release-port: højst 20 % forværring i forhold til baseline. CI-profil: højst 40 % for udvalgte lokale trin; kun relative grænser.

Se [målemetoden](docs/ydeevne.md) og [release-checklisten](docs/release-checkliste.md).
<!-- ydeevne:slut -->

### Udvikling

- Udviklingen foregår her på GitHub: [mahope/tingskriver](https://github.com/mahope/tingskriver). Issues og pull requests er velkomne.
- Et tag på formen `v*` bygger en udgivelse på GitHub Actions og lægger installationsfilen på GitHub Releases.
- Pushes til andre grene end `main` bygger uden at lave en udgivelse.
- Byggevejledning: [docs/BUILDING.md](docs/BUILDING.md). GPUI-appen ligger i `crates/`; den ældre Tauri-app, der udfases, ligger i `frontend/`. Bidrag: [CONTRIBUTING.md](CONTRIBUTING.md) og [AGENTS.md](AGENTS.md).
- Logfiler: `%LOCALAPPDATA%\dk.mahoje.tingskriver\logs\` (`tingskriver.log`, roterer ved 5 MB, de to seneste filer gemmes også). Åbn mappen fra Indstillinger under "Logfiler". Enhedsskift står som `[DEVICE_FOLLOW]`-linjer med tidsstempel.
- Lange optagelser: import og gen-transskription deler ved pauser med overlap, samler ud fra ordtider og gemmer hvert færdigt svar, så en afbrudt kørsel kan genoptages. Se [profiler, checkpoints og testbegrænsninger](docs/transcription-chunks.md).
- Test af diktering: `cargo test -p tingskriver-core dictation` (renskrivning, genvej, dobbelttryk, reservevalg, SQLite-lager og Syv.ai-kaldet mod en falsk server; kører på Linux og i CI).
- GPUI-skærmbilledtest: [headless golden images, Windows-rendering og PR-artefakter](docs/gpui-screenshots.md).
- Lyd-callbacken bruger en låsefri kø til en DSP-arbejdstråd. Se [test og måling af callbacken](docs/audio-callback.md), herunder Windows-målingen af p99 og fejlgrænserne pr. minut.
- Ingen brugsstatistik eller telemetri indsamles.
- Afbrudte referater: ved opstart markeres ventende referater ældre end generationstimeout (15 minutter) som fejlede og kan prøves igen. Et tidligere referat bevares.
- Database: mødesiden henter transskripter med en cursor frem for OFFSET. Kør `cargo test --locked -p tingskriver-core --test database_startup` for indeks, WAL, sikkerhedskopiering og paginering. Benchmarken køres med `cargo test --locked --release -p tingskriver-core --test database_startup three_hour_meeting_loads_in_under_200_ms -- --ignored --nocapture`.

- Test af enhedsskift: `rustc --edition 2021 --test crates/tingskriver-core/src/audio/device_follow.rs -o /tmp/df && /tmp/df` (ren std, kører på Linux; det samme gør CI på hver gren). Manuel test på Windows: optag, tag headsettet af og på igen, og tjek at `audio.mp4` ikke har huller og at `[DEVICE_FOLLOW]`-linjerne i loggen viser skiftet inden for ca. 1 sekund. Tryk også på mute på headsettet i mindst 30 sekunder under optagelsen og tjek, at der ikke kommer noget skift.

Lokal Parakeet, Whisper og Silero-VAD kører i `tingskriver-stt`, så et native
modelnedbrud ikke lukker optagelse, genvej eller tray. Det berørte kald fejler;
næste kald genstarter processen. Kan ONNX Runtime ikke starte, bruger automatisk
VAD energidetektion. Se [bygning og test af sidecaren](docs/BUILDING.md#isolated-local-speech-inference).

### MCP til Claude Code og Codex

Installeren indeholder `tingskriver-mcp.exe`, en lokal stdio-server uden netværksport.
Åbn **Indstillinger → AI-værktøjer (MCP)**, og kopiér opsætningen til din klient.
For en Tauri-installation i standardmappen kan du køre dette i `cmd.exe`:

```bat
claude mcp add tingskriver -- "%LOCALAPPDATA%\Tingskriver\tingskriver-mcp.exe"
```

Codex bruger samme program i `config.toml`. Brug den faktiske absolutte sti,
som knappen i appen kopierer; TOML udvider ikke `%LOCALAPPDATA%`:

```toml
[mcp_servers.tingskriver]
command = 'C:\Users\<brugernavn>\AppData\Local\Tingskriver\tingskriver-mcp.exe'
```

MCP er som standard **slået fra**, også efter opdatering fra en ældre MCP-version.
Det afviger bevidst fra specifikationens standard **Kun markerede møder**:
ingen mødedata bliver tilgængelige, før brugeren aktivt vælger det.
Aktivér serveren i GPUI-appens indstillinger. Mødevalget starter på
**Kun markerede møder**, og alle fire datadele er fravalgt.
Brug **Del med AI-værktøjer** på GPUI-appens mødeside til at dele et møde,
og **Stop deling med AI-værktøjer** til at ophæve delingen.
**Kun metadata** viser titler, datoer, varighed og opgaver, men udelader transskript, referat,
noter og dikteringer; **Fra** giver kun en forklaring. **Alt** omfatter alle møder og dikteringer; de valgte datadele begrænser stadig mødeindholdet. Vælg selv Alt på din egen installation,
hvis det er den ønskede adgang. Ingen installation opgraderes automatisk til Alt.
Læseværktøjer virker uden appen. Handlinger går gennem den åbne app og viser
en notifikation og en logpost. Aflevering bruger de eksisterende mål og
respekterer Kun lokal og Privat tilstand. MCP kan kun anmode om aflevering;
åbn mødet i appen, vælg målet og giv samtykke i **Godkend og aflever referat**,
før køen må sende noget. Se [detaljer og begrænsninger](docs/mcp.md).

**Privatliv:** Data sendt til et AI-værktøj forlader computeren via det
værktøjs udbyder. Lokal MCP-transport gør ikke en ekstern AI-klient lokal.
Læs udbyderens datavilkår, før du giver adgang.

## English

Tingskriver is a privacy-first meeting recorder and transcriber for Windows that runs locally. Meeting content only leaves your machine if you choose an external AI service or approve delivery to a target you configured. It is made for Danish users, is free and open source, and has no Pro version or paywall.

Project page: <https://tingskriver.mahoje.dk>

### MCP for Claude Code and Codex

The installer includes `tingskriver-mcp.exe`, a local stdio server with no
network listener. Open **Settings → AI-værktøjer (MCP)** and copy the exact
Claude Code command or Codex TOML configuration. For a standard Tauri install,
run this in `cmd.exe`:

```bat
claude mcp add tingskriver -- "%LOCALAPPDATA%\Tingskriver\tingskriver-mcp.exe"
```

Codex uses the same executable. Paste the actual absolute path from the app;
TOML does not expand `%LOCALAPPDATA%`:

```toml
[mcp_servers.tingskriver]
command = 'C:\Users\<username>\AppData\Local\Tingskriver\tingskriver-mcp.exe'
```

MCP is **disabled by default**, including upgrades from the earlier MCP version.
This deliberately differs from the specification’s **Marked meetings only**
default: no meeting data is exposed until the user explicitly opts in.
Enable it in the GPUI settings. Meeting selection defaults to **Marked meetings
only**, each meeting starts unshared, and all four content switches start off. Use **Del med AI-værktøjer** on the installed GPUI app's Meetings
page to share a meeting, or **Stop deling med AI-værktøjer** to revoke it.
**Metadata only** exposes titles, dates, duration and tasks, excluding transcripts, summaries, notes and
dictation. **Off** returns an explanation without meeting content. **All**
includes dictation and all meetings; the content switches still apply to meetings; choose it explicitly if wanted on your own installation.
Reads work while the app is closed. Actions require the running app and
produce notifications and log entries. Delivery reuses configured targets
and respects local-only/private settings. MCP only requests delivery; open the
meeting in the app, select the target and explicitly consent through
**Godkend og aflever referat** before the queue can send anything. See [MCP details](docs/mcp.md).

**Privacy:** Content sent to an AI tool leaves your computer through that
tool's provider. Local MCP transport does not make an external AI client local.
Review the provider's data terms before granting access.

![Meeting page, light theme](docs/screenshots/moedeside-lys.png)

| | |
|---|---|
| ![Recording in progress](docs/screenshots/optagelse-i-gang-moerk.png) | ![Meeting page, dark theme](docs/screenshots/moedeside-moerk.png) |

The screenshots use mock data and are generated by `frontend/scripts/screenshots.cjs`. The interface is in Danish.

### Installation

1. Download the installer (`.exe`) from the [latest release](https://github.com/mahope/tingskriver/releases/latest).
2. Run it. The installer is unsigned, so Windows SmartScreen shows a warning. Choose "More info" and then "Run anyway".
3. The app looks for new versions on GitHub and asks before it downloads one. **Indstillinger → Generelt → Opdateringer** turns the automatic check off, sets how often it runs and chooses the stable or beta channel. It never restarts during a recording or dictation; "Genstart senere" installs the update at the next start.

Tingskriver supports Windows 11 (x64) only. Releases contain no macOS or Linux builds, although the code inherited from the upstream project is still in the repository.

### Dictation

Hold `Ctrl+Win`, speak, and release. The text is cleaned up and typed where your cursor is, in any program. Double-tap to dictate hands-free until the next press. A small pill at the bottom of the screen shows the input level and "Skriver …" (writing), and never takes focus from the program you are typing in. The shortcut can be changed under Settings → Diktering.

- **Speech to text:** With a Syv.ai key, Syv.ai (Danish) is used. If Syv.ai fails or takes longer than 2 seconds, the local Parakeet model is used automatically. Without a key, only the local model is used.
- **Cleanup:** Danish fillers ("øh", "altså") are removed and 38 spoken signs become characters ("punktum", "komma", "bindestreg", "skråstreg", "parentes start", "anførselstegn", "snabel-a", "ny linje", plus the Windows voice typing words such as "linjeskift"). "Skriv ordet komma" gives the word instead of the sign. Sentences are capitalised. Optional LLM polishing is off by default, and nothing is ever translated.
- **Numbers and addresses:** Danish formats for numbers, dates, times, amounts, weeks, phone and CVR numbers ("tretten hundrede og halvtreds" → 1.350, "klokken fjorten tredive" → kl. 14.30, "fem tusind kroner" → 5.000 kr.) and spoken e-mail and web addresses ("anna snabel-a eksempel punktum dk" → anna@eksempel.dk). Both can be turned off.
- **Voice commands:** "slet det" removes the text the last dictation inserted and "vælg det" selects it, only while that field still has focus. "Stop diktering" at the end of a dictation is left out of the text. Hands-free dictation still stops only when you press the shortcut.
- **Modes:** Standard, Formel (Outlook, Spark), Chat (Slack, Teams, Discord) and Kode/rå (VS Code, terminals) are chosen by program or window title. In Chat, "send" at the end presses Enter. Modes can be exported and imported as JSON. See [docs/dictation-text.md](docs/dictation-text.md).
- **Dictionary and snippets:** Your own words and names are spelled correctly, and a spoken trigger such as "mit CVR" can insert a fixed block of text. Words marked English keep their English spelling.
- **Insertion:** Text is pasted through the clipboard with `Ctrl+V` and your clipboard is restored afterwards. If the clipboard can't be used or `Ctrl+V` can't be sent, the text is typed character by character instead. Fields that refuse paste themselves get no text, but it can be copied from the history when that is on. During a meeting recording the meeting's microphone track is silent while you dictate, so dictation stays out of the meeting.
- **History:** The last 500 dictations are listed on the "Diktering" page with latency and program, and can be copied again. Audio is kept for 24 hours. Both can be turned off.

**Privacy:** With Syv.ai, only the audio of what you dictate is sent, along with your dictionary words as hints. Without a key, or with "local model only", nothing leaves the computer. The key is stored in Windows Credential Manager, not in Tingskriver's files. The shortcut uses one keyboard hook that only watches the shortcut keys; keystrokes are never stored or logged. Programs running as administrator cannot receive text from Tingskriver (Windows UIPI), so do not run Tingskriver as administrator.

### Microphone switching and mute

During a recording Tingskriver follows the Windows default devices. It only switches microphone when the active microphone actually fails:

- the device is removed or disabled (e.g. the headset is unplugged or Bluetooth drops),
- Windows picks another default device,
- the audio stream reports an error (e.g. `AUDCLNT_E_DEVICE_INVALIDATED`),
- the audio stream delivers no audio frames at all for 2 seconds.

Mute never switches microphone. That covers the mute button on the headset, mute in Windows and low volume: a muted microphone still delivers frames, they just contain silence, and the recording stays on it. The log writes one "silent frames ignored" line each time a silent stretch begins, and "delivers sound again" when sound returns. When the headset comes back after a real failure, the recording switches back to it.

### About

Tingskriver is a fork of [Meetily](https://github.com/Zackriya-Solutions/meetily) by Zackriya Solutions (MIT License). Tingskriver is not affiliated with, endorsed by or sponsored by Zackriya Solutions. See [NOTICE.md](NOTICE.md), [LICENSE.md](LICENSE.md) and [THIRD_PARTY_LICENSES.md](THIRD_PARTY_LICENSES.md) for licenses and third-party components, including FFmpeg (GPL-3.0).

### Development

- Development happens here on GitHub: [mahope/tingskriver](https://github.com/mahope/tingskriver). Issues and pull requests are welcome.
- Pushing a `v*` tag builds a release on GitHub Actions and publishes the installer on GitHub Releases.
- Pushes to branches other than `main` build without creating a release.
- Build instructions: [docs/BUILDING.md](docs/BUILDING.md). The GPUI app lives in `crates/`; the older Tauri app, which is being phased out, lives in `frontend/`. Contributing: [CONTRIBUTING.md](CONTRIBUTING.md) and [AGENTS.md](AGENTS.md).
- Log files: `%LOCALAPPDATA%\dk.mahoje.tingskriver\logs\` (`tingskriver.log`, rotates at 5 MB, the two previous files are kept). Open the folder from Settings under "Logfiler". Device switches appear as `[DEVICE_FOLLOW]` lines with timestamps.
- Testing dictation: `cargo test -p tingskriver-core dictation` (cleanup, shortcut, double tap, fallback decisions, the SQLite store and the Syv.ai request against a fake server; runs on Linux and in CI).
- No usage analytics or telemetry is collected.
- Interrupted summaries: startup marks pending summaries older than the generation timeout (15 minutes) as failed so they can be retried, preserving any previous summary.
- Database: the meeting view loads transcripts using a cursor instead of OFFSET. Run `cargo test --locked -p tingskriver-core --test database_startup` for index, WAL, backup and pagination checks. Run the benchmark with `cargo test --locked --release -p tingskriver-core --test database_startup three_hour_meeting_loads_in_under_200_ms -- --ignored --nocapture`.
- [Dictation modes](docs/dictation-modes.md) collect per-program provider, language, style and output rules, with versioned JSON import/export.
- [Transcription queue](docs/transcription-queue.md) documents the persistent core queue, retry policy, result versions and remaining host integration.

- Testing device switching: `rustc --edition 2021 --test crates/tingskriver-core/src/audio/device_follow.rs -o /tmp/df && /tmp/df` (plain std, runs on Linux; CI runs it on every branch). Manual test on Windows: record, take the headset off and put it on again, and check that `audio.mp4` has no gaps and the `[DEVICE_FOLLOW]` lines in the log show the switch within about a second. Also press mute on the headset for at least 30 seconds while recording and check that no switch happens.

Core I/O checks: `scripts/check-async-io-guard.sh` verifies that Clippy rejects
blocking HTTP and direct file reads in async modules. See
[the async I/O boundary](docs/arkitektur.md#async-io-boundary) for the executor
contract and the HTTP deadlines.

### Langtidstest af optagelse

Den separate [tre timers ydelsestest](docs/recording-soak.md) kører natligt og
manuelt med syntetisk lyd på to spor, RAM/CPU/filstørrelse og tvunget processtop.
Den påvirker ikke den almindelige CI.

### Recovery from disk (core)

On startup both desktop hosts scan the recordings folder independently of webview storage. `tingskriver_core::recover::scan(root)` lists unfinished recordings with readable raw audio, duration, last-write time (Unix milliseconds), and track kinds. `startup_recordings()` returns the startup snapshot. Empty and header-only folders and folders with a live writer in this process are excluded. An unreadable directory entry is logged and skipped.

`recover::restore(root, id, pool, ffmpeg)` repairs and verifies the audio before registering the meeting in SQLite. Retries reuse the meeting ID; raw tracks remain available until acknowledged through the existing verified cleanup API. If database persistence fails after encoding, a disk marker keeps the recording discoverable. `restore_and_transcribe(host, id)` then uses the normal saved-file transcription path. Recovery uses the configured transcription provider and model, and matches existing meeting folders by canonical path (including Windows verbatim paths). The recovery offer itself belongs to the meeting-list UI.

Run `cargo test --locked -p tingskriver-core recover::tests` for complete, truncated, empty, persistence-failure, and killed-writer fixtures (encoding tests skip without FFmpeg; Linux CI installs it). The killed-writer test terminates a separate process recording both tracks and restores into a fresh database, with a maximum two-second loss assertion.

### About the GPUI app

Open **Indstillinger → Om**, **Om** in the sidebar, or **Om** in the Windows
tray menu. The page shows the Cargo workspace version (also used by the GPUI
Velopack and Tauri NSIS installers), build date, commit, channel and platform. Licenses,
third-party notices and the privacy policy are bundled for offline reading.
**Kopiér diagnoseoplysninger** copies build information, the detected GPU backend and
allowlisted identifiers of loaded Whisper/Parakeet models. Unknown model
identifiers are redacted; unloaded models are explicitly marked. Opening this page makes no
network requests. The contact button opens the project website only on request.
**Søg efter opdateringer** is the exception: it asks GitHub for a newer version, and the **Opdateringer** line shows the last result.

For a repeatable GPUI keyboard/screenshot smoke test with isolated empty data,
run `python3 scripts/screenshot-about.py target/debug/tingskriver-app /tmp/about-shots`
after building the app. It opens About with Tab/Enter, copies diagnostics with
Tab/Enter, checks the safe fields, verifies keyboard scrolling in each embedded
document and captures light/dark PNGs. Documents support arrow keys, Page Up/Down
and Home/End. It requires
Xvfb, xdotool, xclip and ImageMagick; it does not install packages. These are
smoke captures rather than pixel-perfect golden comparisons.
