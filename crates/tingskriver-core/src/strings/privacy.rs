//! The Privatliv page (#84), the tray entry for private mode and the copyable
//! data flow overview.

catalogue! {
    TITLE = "Privatliv";
    SECTION_HELP = "Se hvad der forlader pc'en, og styr privat tilstand, \"Kun lokal\" og automatisk sletning";
    OPEN = "Åbn privatliv";

    FLOWS_TITLE = "Det kan forlade pc'en";
    FLOWS_HELP = "Bygget ud fra dine indstillinger lige nu. Den viser mulige modtagere, ikke en log over sendte data.";
    FLOWS_LOADING = "Læser indstillingerne …";
    FLOWS_FAILED = "Datastrømmene kunne ikke læses";
    FLOWS_NOTHING_LEAVES = "Ingen af de viste funktioner sender noget ud af pc'en.";
    FLOWS_FOOTNOTE = "Henter du en model, henter Tingskriver den over internettet. Links i appen åbnes i din browser.";
    FLOWS_COPY = "Kopiér oversigt";
    FLOWS_COPIED = "Oversigten er kopieret";
    FLOWS_HEADING = "Tingskriver: datastrømme";
    FLOWS_REFRESH = "Opdatér";
    LEAVES = "Forlader pc'en";
    STAYS = "Bliver på pc'en";

    FUNCTION_TRANSCRIPTION = "Transskription af møder";
    FUNCTION_DICTATION = "Diktering";
    FUNCTION_POLISH = "Polering af diktering";
    FUNCTION_SUMMARY = "Referat";
    FUNCTION_MEASUREMENT = "Måling";
    FUNCTION_DELIVERY = "Aflevering af referat";
    FUNCTION_MCP = "AI-værktøjer (MCP)";
    FUNCTION_CALENDAR = "Kalender";
    FUNCTION_UPDATES = "Opdateringstjek";

    DATA_AUDIO = "Lyd";
    DATA_AUDIO_DICTIONARY = "Lyd og ordbog";
    DATA_SAMPLE = "Din lydprøve";
    DATA_DICTATED_TEXT = "Dikteret tekst";
    DATA_SUMMARY = "Transskript, noter og prompt";
    DATA_DELIVERY = "Transskript, referat, noter og mødeoplysninger";
    DATA_MCP_METADATA = "Titler, datoer, varighed og opgaver";
    DATA_MCP_MEETINGS = "Mødeoplysninger";
    DATA_MCP_SUMMARY = "referat og opgaver";
    DATA_MCP_NOTES = "noter";
    DATA_MCP_TRANSCRIPT = "transskript";
    DATA_MCP_SPEAKERS = "talere";
    DATA_MCP_DICTATIONS = "dikteringer";
    DATA_CALENDAR = "Forespørgsel med din IP-adresse";
    DATA_UPDATES = "IP-adresse og versionsnummer";

    DESTINATION_LOCAL = "Indbygget lokal model";
    DESTINATION_CUSTOM = "Din egen adresse";
    DESTINATION_MCP = "Det AI-værktøj, du har forbundet";
    DESTINATION_CALENDAR = "Værten bag din private kalenderadresse";
    DESTINATION_UPDATES = "GitHub";
    DELIVERY_FOLDER = "mappe";

    LOCAL_ONLY_TITLE = "Kun lokal";
    LOCAL_ONLY_HINT = "Blokerer alle AI-udbydere over netværket og al aflevering. Kalender, AI-værktøjer (MCP), opdateringstjek og hentning af modeller er ikke omfattet.";
    LOCAL_ONLY_SAVE_FAILED = "\"Kun lokal\" kunne ikke gemmes";

    PRIVATE_TITLE = "Privat tilstand";
    PRIVATE_HINT = "Diktering gemmer hverken tekst, lyd eller statistik, og aflevering sættes på pause. Mødeoptagelser gemmes som normalt. Tilstanden er altid slået fra efter en genstart.";
    PRIVATE_HOURS = "Slå automatisk fra";
    PRIVATE_HOURS_NEVER = "Kun manuelt";
    PRIVATE_HOURS_1 = "Efter 1 time";
    PRIVATE_HOURS_4 = "Efter 4 timer";
    PRIVATE_HOURS_8 = "Efter 8 timer";
    PRIVATE_ON = "Privat tilstand er slået til";
    TRAY_PRIVATE_ON = "Slå privat tilstand til";
    TRAY_PRIVATE_OFF = "Slå privat tilstand fra";
    TRAY_PRIVATE_TOOLTIP = "Privat tilstand";

    RETENTION_TITLE = "Automatisk sletning af lyd";
    RETENTION_HELP = "Tekst, referat og noter bevares. Lydfilerne slettes permanent og lægges ikke i papirkurven.";
    RETENTION_WARNING = "Når lyden er slettet, kan transskriptionen ikke køres igen.";
    RETENTION_DICTATION = "Lyd fra diktering";
    RETENTION_MEETING = "Lyd fra møder";
    RETENTION_MEETING_HELP = "Et møde mister først lyden, når det har en færdig transskription. Alderen regnes fra mødet, også for møder du allerede har.";
    KEEP_IMMEDIATELY = "Gem ikke";
    KEEP_24_HOURS = "24 timer";
    KEEP_7_DAYS = "7 dage";
    KEEP_30_DAYS = "30 dage";
    KEEP_FOREVER = "Aldrig slet";
    CONFIRM_TITLE = "Slet lyd automatisk?";
    CONFIRM_MEETING = "Lyden fra møder, der allerede er ældre end grænsen, slettes med det samme. Transskriptionen kan derefter ikke køres igen.";
    CONFIRM_DICTATION = "Gemt lyd fra dikteringer slettes med det samme og bliver ikke gemt fremover. Transskriptionen kan derefter ikke køres igen.";
    CONFIRM_OK = "Slet automatisk";
    CONFIRM_CANCEL = "Annuller";

    SETTINGS_UNREADABLE = "Privatlivsindstillingerne kunne ikke læses. Der slettes ikke noget.";
    SETTINGS_SAVE_FAILED = "Privatlivsindstillingerne kunne ikke gemmes";
    CLEANUP_FAILED = "Gammel lyd kunne ikke slettes. Tingskriver prøver igen senere.";

    CLEANUP_OLD_APP = "Valget er gemt, men der slettes ingen mødelyd, så længe den gamle Tingskriver er åben. Når du har lukket den, slettes lyden automatisk.";

    LINK_TITLE = "Privatlivsteksten";
    LINK_HELP = "Hele teksten om, hvad der sendes hvorhen, og hvordan du slår det fra";
    LINK = "Læs privatlivsteksten";
}
