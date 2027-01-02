# OpenAI-modeller

Gælder kun, hvis brugeren har valgt OpenAI og lagt sin egen nøgle ind. Koden står i `crates/tingskriver-core/src/providers/openai_models.rs`.

| Brug | Standard |
|---|---|
| Referat og tekst | `gpt-6-luna` |
| Tale til tekst | `gpt-transcribe` |

## Modeller, OpenAI lukker

Kilde: [OpenAIs side om udfasning](https://developers.openai.com/api/docs/deprecations), læst 2/1-2027.

| Lukker | Modeller | OpenAI anbefaler | Tingskriver skifter til |
|---|---|---|---|
| 14/1-2027 | `gpt-4o`, `gpt-4o-2024-08-06`, `gpt-4o-2024-11-20`, `gpt-4o-mini`, `gpt-4o-mini-2024-07-18`, `gpt-4.1`, `gpt-4.1-mini` | `gpt-6-luna` | `gpt-6-luna` |
| 26/2-2027 | `whisper-1`, `gpt-4o-transcribe`, `gpt-4o-mini-transcribe`, `gpt-4o-transcribe-diarize` | `gpt-transcribe` eller `gpt-live-transcribe` | `gpt-transcribe` |
| 11/12-2026 (lukket) | `gpt-5`, `o3` | `gpt-6.2-sol` | `gpt-6-luna` |
| 11/12-2026 (lukket) | `gpt-5-mini` | `gpt-6.1-terra` | `gpt-6-luna` |
| 11/12-2026 (lukket) | `gpt-5-nano` | `gpt-6-luna` | `gpt-6-luna` |
| 23/10-2026 eller før (lukket) | `gpt-3.5-turbo`, `gpt-4`, `gpt-4-turbo`, `gpt-4.1-nano`, `o1`, `o1-mini`, `o3-mini`, `o4-mini` | varierer | `gpt-6-luna` |

Alle skifter til den billigste af de nye, så en opdatering ikke vælger en dyrere model for brugeren. `gpt-6.1-terra` og `gpt-6.2-sol` kan vælges i indstillingerne.

## Gemte valg

- Et gemt valg af en model på listen skiftes, når appen starter: `settings` og `transcript_settings` i databasen og `providers.json`.
- Et tomt valg bliver ved med at være tomt og følger udbyderens standard.
- En egen model (fx `ft:…`) eller en model, der ikke står på listen, røres ikke. En `ft:`-model lukker sammen med sin grundmodel, og så skal brugeren selv vælge en ny.
- Samme modelnavn hos en anden udbyder (OpenRouter, Azure, egen server) røres ikke. Kun adresser under `api.openai.com` tæller.

## Forskelle i kaldet

- OpenAIs nuværende tekstmodeller bruger `max_completion_tokens` og afviser `temperature` og `top_p`. Kald til `api.openai.com` tilpasses, kald til andre adresser gør ikke.
- Modellerne ræsonnerer, før de svarer, og det tæller med i grænsen. Har kaldet en grænse (fx titlen på et møde), beder appen `gpt-6-luna`, `gpt-6.1-terra` og `gpt-5.6`-modellerne om at lade være. Andre modeller, fx `gpt-6.2-sol`, kan ikke lade være og får 25.000 tokens oveni.
- `backend/` bruger Responses API til OpenAI, fordi strukturerede svar bruger funktionskald, som Chat Completions afviser, mens modellen ræsonnerer.
- `gpt-transcribe` bruger `languages[]` i stedet for `language` og svarer kun med ren tekst. Den giver hverken tidsstempler eller talere. Skal et kald bruge tidsstempler, springes den over, før lyden sendes, og næste led i kæden tager over.
