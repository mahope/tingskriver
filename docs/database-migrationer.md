# Databasemigrationer, opgradering og tilbagerulning

Databasen (`meeting_minutes.sqlite`) deles af GPUI-appen og den gamle
Tauri-app, og en bruger kan rulle tilbage til en ældre installer. Migreringerne
ligger i `crates/tingskriver-core/migrations/` og køres af
`DatabaseManager::open_at` (`database/manager.rs`).

## En nyere database åbnes aldrig med en ældre version

Før noget forbinder til filen i skrivetilstand læser
`init::unknown_applied_migrations` tabellen `_sqlx_migrations` skrivebeskyttet
(`immutable`, når der ikke ligger en `-wal` eller `-journal`, så SQLite ikke
engang opretter `-shm`). Har databasen migreringer, som denne version ikke
kender, returnerer `open` `DbInitError::NewerDatabase`:

- Tekst i appen: "Databasen er oprettet af en nyere Tingskriver. Opdatér
  Tingskriver." Rådet siger, at mødernes data er urørte.
- Databasefilen og dens `-wal` ændres ikke. Versionskontrollen køres før
  sikkerhedskopien, også når en `-wal` eller `-journal` ligger tilbage.
  Der tages ingen sikkerhedskopi af en kendt nyere database. Afvises databasen
  først af det efterfølgende tjek i `open_at` eller migratoren, fjernes en
  eventuel sikkerhedskopi igen. Appen viser fejlsiden.
- `kind_from_migrate` mapper også sqlx' `VersionMissing` hertil, hvis
  forhåndskontrollen skulle blive overhalet af et løb.

### Hvorfor ikke `set_ignore_missing`?

`Migrator::set_ignore_missing` findes i sqlx 0.8.6 og kunne lade additive
nyere migreringer passere. Det er valgt fra: `_sqlx_migrations` gemmer kun
version, beskrivelse og checksum, ikke SQL'en, så en ældre version kan ikke se,
om den ukendte migration er additiv eller har omdøbt, droppet eller ændret en
kolonne. At åbne og skrive til et skema, man ikke kender, kan ødelægge data
for begge versioner. Derfor afvises **alle** ukendte migreringer.

### `-- breaking`

En migration, der ikke er bagudkompatibel (DROP, RENAME, ændret kolonnetype
eller betydning, ændret CHECK), skal have en linje `-- breaking: <hvorfor>`
øverst i filen. I dag afvises alle nyere databaser uanset mærket, så mærket
ændrer ikke adfærden; det er til reviewet og til en senere lempelse, hvis
additive migreringer skal kunne åbnes (så skal kompatibilitetsgulvet gemmes i
databasen af selve migrationen, fordi buildet ikke kan læse en migration, det
ikke kender). Skriv ikke en additiv migration uden mærke, hvis du er i tvivl.

## Tilbagerulning af installer

1. Rul tilbage til en ældre installer. Den ser den nyere database og viser
   fejlsiden ovenfor. Intet er ændret.
2. Installér den nyeste Tingskriver igen. Databasen åbner som før.
3. Skal den ældre version bruges alligevel, så brug kopien fra før
   opdateringen, se nedenfor.

## Kopien fra før en opgradering

Mangler databasen en migration, tager `database/upgrade_copy.rs` en kopi, før
skemaet ændres første gang. Kopien ligger i

    %APPDATA%\dk.mahoje.tingskriver\backups\before-upgrade-<fra>-to-<til>\meeting_minutes.sqlite

hvor `<fra>` og `<til>` er den nyeste migration før og efter.

- SQLite skriver selv kopien (`VACUUM INTO`), så ændringer, der kun ligger i en
  `-wal`, er med. Den skrives i en mappe, der ender på `.partial`, og får først
  sit navn, når den er kontrolleret: `integrity_check`, samme tabeller og samme
  antal rækker. En afbrudt kopi ryddes væk ved næste start.
- Kræver databasens størrelse plus 512 MB fri plads. Er der ikke plads, eller
  kan kopien ikke laves eller kontrolleres, opdateres databasen ikke, og appen
  viser hvorfor.
- En færdig kopi ændres, overskrives og slettes aldrig af appen selv. Gentages
  starten efter en mislykket opgradering, bruges den kopi, der er der. Er
  databasen ændret siden, får den nye kopi et nummer i navnet (`-2`, `-3`).
- Kopien har også møder, der siden slettes i appen. Indstillinger > Generelt >
  Placering af data viser kopierne med dato og størrelse og en knap til at
  slette dem (`database/copies.rs`), også dem, der er taget, fordi databasen
  ikke kunne åbnes. Findes der en kopi, siger spørgsmålet før sletning af et
  møde det.
- API-nøgler, som ældre versioner gemte i databasen, bliver tømt i kopien, også
  i selve filen. Databasen beholder dem, til appen har flyttet dem til Windows
  Credential Manager. Går man tilbage til en version, der læste nøglerne i
  databasen, skal de skrives ind igen.
- Kun `meeting_minutes.sqlite` kopieres, ikke `dictation.sqlite` eller
  indstillingsfilerne. Ved flytning fra en gammel `meeting_minutes.db` er den
  oprindelige fil selv kopien.

### Tilbage til 0.5.2

1. Afslut Tingskriver helt, også fra ikonet ved uret.
2. Afinstallér Tingskriver med "Slet data ved afinstallation" slået fra, og
   installér 0.5.2. Start den ikke endnu.
3. Flyt `meeting_minutes.sqlite` og eventuelle `meeting_minutes.sqlite-wal` og
   `-shm` fra datamappen til en anden mappe. Gem dem: de har alt, der er lavet
   siden opdateringen.
4. Kopiér `meeting_minutes.sqlite` fra mappen `before-upgrade-…` til
   datamappen, og start 0.5.2.

Modelvalget i `providers.json` er ikke skiftet tilbage. 0.5.2 kan ikke bruge de
nye OpenAI-modeller, og de gamle lukker 14/1-2027.
Møder lavet efter opdateringen er ikke med. Optagelserne i Musik-mappen er
urørte. 0.5.2 opdaterer sig selv igen, når der ligger en nyere stabil udgave på
GitHub. Vil man blive på 0.5.2, skal miljøvariablen `TINGSKRIVER_UPDATE_FEED`
være `off`. Med den nyeste version igen lægges filerne fra punkt 3 tilbage på
samme måde.

## Tests

`.github/workflows/upgrade-test.yml` prøver hele vejen på Windows med opdigtede
data: 0.5.2 opdaterer sig selv, rulles tilbage, åbner kopien fra før
opgraderingen og opdateres igen. 0.5.2 er fra
før forhåndskontrollen, men afviser også den nyere database uden at ændre
rækkerne.

`crates/tingskriver-core/tests/database_upgrade.rs`:

- `database_with_a_newer_migration_is_refused_and_left_byte_identical` og
  `newer_database_in_wal_mode_is_refused_without_changing_the_file`.
  WAL-testen holder skriveren åben med checkpoint slået fra og kontrollerer
  SHA-256 af database og WAL samt uændrede backups over to åbninger.
- `every_upgrade_keeps_a_copy_the_older_version_can_open` tager samme vej fra
  hver ældre version og åbner kopien med kun den versions migreringer.
  `start_killed_while_copying_is_repaired_by_the_next` slår processen ihjel
  midt i kopien, og `upgrade_that_keeps_failing_keeps_one_copy_and_points_to_it`
  starter tre gange på en migration, der fejler. Den fulde disk prøves i
  `upgrade_copy.rs` på en lille disk, som `rust.yml` opretter.
- `every_older_schema_version_upgrades_without_losing_rows` bygger en
  database for hvert præfiks af migreringerne (en rigtig gammel version),
  indsætter møder og transskriptioner, åbner med de nyeste migreringer og
  kontrollerer, at intet er tabt. Den dækker automatisk hver ny migration, så
  en ny migration kræver kun, at testen stadig er grøn. Kræver migrationen
  data i nye tabeller, så udvid `seeded_database_before_search_and_note_blocks_keeps_everything`
  (eller tilføj en tilsvarende test) med rækker, der viser, at de bevares.

## Flytning fra Tauri-appen (#282)

Tauri-appen og GPUI-appen bruger samme datamappe, så flytningen kopierer intet.
Hjælperen i `frontend/src-tauri/src/move_to_gpui.rs` tager først en oversigt
over mappen og en kopi af databasen (`backups/database-<id>`), kører så NSIS-
afinstalleren og sammenligner bagefter (`install/tauri_data.rs`). Mangler eller
er noget blevet kortere, logges det, og en slettet database lægges tilbage fra
kopien. GPUI-appen opgraderer skemaet ved første start som beskrevet ovenfor.
`crates/tingskriver-core/tests/tauri_move.rs` kører forløbet på en seed fra en
Tauri-installation (database før søgeindekset, indstillinger, modeller og en
optagelse) og på en afinstaller, der sletter databasen og modellerne.
