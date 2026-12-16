# Changelog

Newest first. Home Assistant shows this on the add-on's page and when an update is offered.

## 0.2.44 — 16 Dec 2026
- The AI models tab follows the app's providers: Mistral is gone, and NVIDIA NIM, Cohere and Cloudflare
  Workers AI are listed with the model each television asks by default. NVIDIA's list is read by the main
  television; Cohere's and Cloudflare's are not read, and the tab says so. A list Mistral left behind is
  dropped.
- The key vault names the Gemini key `gemini_api_key`. A vault that saved it as `google_ai_key` is
  renamed when it is read; if both names hold a value, the new one is kept.

## 0.2.43 — 12 Dec 2026
- Categories made before 0.2.42 no longer show in every country: each shows only in the countries where
  it has channels. To list one in a country where it has none yet, add a category of the same name there.

## 0.2.42 — 12 Dec 2026
- A category you add appears only in the country whose list you added it in. Categories made before this
  still show everywhere; delete one from a country's list to take it out of that country only.

## 0.2.41 — 12 Dec 2026
- Deleting one of your own categories on a country's page removes it from that country only: its channels
  there go back to their automatic groups, and every other country keeps the category and its channels.
  Adding a category of the same name on that page brings it back.

## 0.2.40 — 11 Dec 2026
- The order you give the categories for a country now reaches the televisions: the guide's category
  tabs, each with its folders, follow it (needs the television update of the same day).

## 0.2.39 — 11 Dec 2026
- Spreadsheet bulk actions: "Select all shown" ticks every channel on the page as filtered, "Deselect all"
  clears them, and a count says how many are selected.

## 0.2.38 — 11 Dec 2026
- Folders in every category work per country, as Sports Extra's always have. The Sports Extra page is now
  "Folders", with a Category picker: TV Extra, every other category and the household's own categories. A
  folder given a country is listed only there (a "Latino" folder in TV Extra for the USA, none for the UK),
  its channels move with it, and each country keeps its own folder order.

## 0.2.37 — 11 Dec 2026
- New "AI models" tab: once a day, which free model each AI provider should be asked, checked against the
  provider's own live list, with OpenRouter's free models and prices. The televisions are sent the
  recommendation. The Companion reads OpenRouter's public list itself; the household's main television reads
  the other providers' lists with its own keys (a list request, no allowance spent) and sends only model names.
  No key is sent to or kept by the Companion.

## 0.2.36 — 11 Dec 2026
- Spreadsheet page: every category's own folders (TV Extra, Sports Extra, the household's categories)
  can be chosen as a channel's Aurelis group, on each row and in Apply to selected.

## 0.2.35 — 11 Dec 2026
- Channels page: Sports Extra and TV Extra take folders of your own, like any other category: add,
  rename and delete them, and a folder inside a folder.
- Folders can be put in order with ↑ and ↓ (a folder's own folders move with it), saved per country.
  Every television lists the guide's folder tabs in that order.

## 0.2.34 — 11 Dec 2026
- Jev checks can be asked by the Companion for the whole house. A Jev job is sent at once, with no
  free-slot wait, because Jev is the household's own paid service and is switched on deliberately.
  It never shares a job with a chat provider, and a Jev job must allow paying.

## 0.2.33 — 11 Dec 2026
- Recordings: a stream the provider refuses now reads "the provider refused the stream (HTTP 454)"
  instead of "unknown status code".

## 0.2.32 — 11 Dec 2026
- Starter channel list: the section heading shows when the list was saved and how many channels it
  holds ("none saved yet" otherwise), and Save and Load return to the section, opened.
