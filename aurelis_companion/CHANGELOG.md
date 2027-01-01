# Changelog

Newest first. Home Assistant shows this on the add-on's page and when an update is offered.

## 0.2.80 — 1 Jan 2027

- **Channels to sort, in a list of their own.** "To sort" is at the top of the groups on the Channels page. It holds the channels that are new to your house, and any that are in no group or have no country. Tick one, several or
  all of them, choose a category, a folder or a country, and press Move. Shift picks a run of them, and pressing a provider's category lists only its channels.
- **Right where it is? Say so,** with "Leave where they are", and it goes off the list and does not come back.
- **The list is only on this page.** Until you move a channel, the televisions keep it where they put it. Everything you have today counts as known, so the list starts with what is in no group. The Overview page says when
  something is waiting.
- **Channels moved from the list go to the end of a group you have put in order,** with the next number, and a group you have not ordered stays in its own order.
- **Moving channels in the Spreadsheet works again.** When two televisions listed the same channel under one number, every move of several channels was refused, whichever they were.
- **A folder in Entertainment keeps to its country.** A country given to one had no effect.

## 0.2.79 — 1 Jan 2027

- **A channel's own trailers come out with the adverts.** They were left in, because they run for no fixed length as adverts do. The Companion now listens for what comes round again in the same file, such as the sponsor's clip at each
  end of a break and the channel's sting, and takes a break out as far as that. A clip that belongs to the programme, such as a quiz's sting, is left alone.
- **A download begins and ends with its programme,** also when that was over some minutes before its listed time and the channel went on with adverts and trailers.
- **A break with a piece missing goes whole.** When a few seconds of the provider's stream were lost in the middle of a break, half of its adverts stayed in.
- **What you already have is gone over once more,** one at a time, when nothing is recording and nobody is watching it. Downloads are cut again where something was left. In recordings, which are never cut, the marked breaks reach further.
- **Diagnostics shows what was heard in a recording.** When adverts or a channel's own trailers are left in, or something is missing, its silences and how loud it was are listed there, for the last twelve recordings. Until
  now a recording had to be copied off the computer to find out why.

## 0.2.78 — 1 Jan 2027

- **It says when its own network line is slow.** The Overview page and the log give the speed when the computer's network cable runs below 100 Mbps. A worn cable or socket can bring it down to 10, which is too
  little for two HD channels at once, and nothing said so until now.
- **The aerial's guide is only kept when it was heard properly.** The first reading stopped after 18 seconds, because the tuner did not answer while it was sending, and a small part of the guide was given to the
  house as the whole. A tuner that is slow to answer is now listened to all the same. A reading that is cut short in its first half minute is not kept.
- **What the Companion cannot read well is left to the televisions.** On a slow line, or when it cannot reach the tuner, it says so, and each television reads the aerial for itself. An old copy is no longer
  given out in place of that.

## 0.2.77 — 1 Jan 2027

- **It keeps every guide the house uses, not only the guide files.** The aerial's own guide, Freeview's week ahead and the listings some providers give one channel at a time were read by every television for
  itself. The Companion now reads each of them once and gives it to all.
- **"TV guides" lists them all,** and says of every source without a guide why it has none, such as a camera or a library of films.
- **It borrows an aerial tuner only when nobody needs one.** About once an hour, for up to a minute, when no tuner is in use and no recording from the aerial is about to begin. It gives
  it back the moment somebody starts to watch. A box with one tuner is left alone.
- **A website or provider that says no is left alone by the whole house** for some hours, and what is held goes on being used.
- The televisions need the app of the same day. Older ones go on reading these guides for themselves, as before.

## 0.2.76 — 31 Dec 2026

- **A television that joins a recording has a picture at once.** Some providers send ten seconds of a channel at a time, and a television that joined between two of them had to wait for the next. The Companion now
  keeps the last 20 seconds of each channel it is receiving, and starts a television far enough back that the picture lasts until more arrives.
- **"Stop and delete" deletes.** A recording that was running was stopped, and then left on the disk. It now goes within a second or two, with every part of it, and is no longer listed from the moment you ask. Recordings that were
  stopped before this update are left where they are: delete them from the list if you do not want them.
- **A television that leaves the shared connection is counted.** It used to go to the provider by itself when its picture stopped, and the Companion went on counting one connection where there were two. The
  television now says so, and is asked to come back.
- **The space used is added up from the recordings themselves.** The total could go wrong after a delete, even below nothing.
- The third needs the television app of the same day. With an older one the picture still stops for two or three seconds as it moves over.

## 0.2.75 — 31 Dec 2026

- **A recording is no longer lost to one refusal.** Three programmes in one evening were given up the moment the provider said no. It is now asked again until the
  programme ends, at the channel's other addresses and providers first, and never more than once a minute for long. The Overview page says when
  a recording is waiting, and why.
- **One connection for a channel, whoever wants it.** A recording and a television watching the same channel took one connection each. The television is now asked to take its
  picture from the Companion, which is receiving the channel already.
- **Recordings count.** The Companion now counts its own recordings when a television asks whether a provider has a connection to spare.
- **A provider's connections are counted for the whole house.** Each television has an id of its own for a provider, and the Companion counted by that, so two televisions never
  counted against each other, and a recording booked on one did not know that another was watching. They are counted by the account now.
- **A channel that is being received can be watched with every connection in use.** A television asks which of a channel's addresses is coming in here already, before it tells anybody that all lines are busy.
- This needs the television app of the same day. With an older one, recordings are still asked for again, but at the one address they were booked with.

## 0.2.74 — 29 Dec 2026

- **Programmes that follow one another on a channel are all recorded.** The minutes added before and after each programme made neighbours overlap,
  and the Companion refused the one in the middle: the second of three episodes on Sky Documentaries was never booked. Only a booking of the same
  programme is refused now, and it says which one it is.
- **Recordings that overlap on one channel share one connection to the provider**, so the extra minutes do not take a second one from the household.
- **Televisions can find one another's recordings again.** Each says where it shares them, sealed so that only the household's televisions can read
  it, and the Companion passes that on. This needs the television app of the same day.
- Choosing what to do about a clash on the Companion's page no longer hangs.
- **Groq's default model is now `openai/gpt-oss-120b`**, a production model. Qwen 3.8 27B is free on the same terms, but Groq calls it a preview and may
  withdraw it, so it stays on the board as an extra.
- **Cloudflare's free default is Gemma 4 26B-A4B**, then GLM 4.7 Flash, then Qwen 3.8 27B: Gemma scores higher and uses far less of the day's free allowance.

## 0.2.73 — 26 Dec 2026

- **A booked recording follows its provider to a new address.** A booking kept the address it was made with, so one made before SimplyVPS
  moved would have failed. The main television now tells the Companion, and the booking is changed where it stands. This needs the
  television app of the same day.
- The free AI models that arrived this week are on the model board: Gemini's list ends with Gemma 4 31B, and NVIDIA's gains Inkling 2 Small and
  Qwen4 35B, strongest first.

## 0.2.72 — 25 Dec 2026

- **One login is one guide.** SimplyVPS was listed twice, on ports 80 and 2086, and its whole guide was kept and checked twice. The same login on the
  same server is now one guide, whatever port a television sends, and whether or not the provider is answering. The newer copy is kept and
  the other is deleted.
- When a provider does not answer at one address, its other one is tried straight away, and the one that answers is used from then on.
- A web page or an empty reply sent in place of a guide no longer replaces the guide that is held.

## 0.2.71 — 24 Dec 2026

- **Finished AI work no longer lies here uncollected.** The Companion now remembers which television asked for each piece and
  tells it what is ready, so a piece is still collected when a reply was lost or the television restarted. This needs the
  television app of the same day; an older one is served as before.
- The Overview says when finished pieces have not been collected within twenty minutes, how many there are and for how long.

## 0.2.70 — 24 Dec 2026

- **AI work starts again sooner after a quiet spell.** When the only AI provider that is answering goes quiet, it is tried again
  after half a minute, then after one, two and at most three minutes. It had been left alone for up to half an hour, with nobody
  else to do the work. While another provider is writing, a quiet one is still left alone for longer.
- Each try goes to a different piece, so one slow piece cannot stay at the front.
- Nothing is paid for any sooner because of this, and the limit of 10 paid pieces an edition is unchanged.

## 0.2.69 — 24 Dec 2026

- **AI work no longer piles up.** A piece that was refused once could wait hours before it was asked again, because new work
  always went first. Pieces now take turns, and one whose page is about to print goes to the front at once.
- **One slow AI provider no longer holds up everything.** A provider that is busy or does not answer is left alone for a while
  for all the work, not found out again by every piece, a minute at a time.
- **A used-up free allowance is left alone** until it has something again: Groq says when, and Cohere's month is checked every
  six hours.
- A piece that has waited three hours for a free answer can now reach a paid provider, as your settings allow. It waits once
  more for a free one that is only busy. The limit of 10 paid pieces an edition is unchanged.

## 0.2.68 — 24 Dec 2026

- Skipping quickly through a channel that is behind live no longer loses what was kept. The television closes one stream before it opens the next; when that took more than three seconds, the channel was let go in between.
- **The log is worth reading.** The questions every television asks all day long are no longer written down one by one, so what
  happened to a recording or a paused channel stays in it for days, not minutes. Anything refused, failed or slow is still there.

## 0.2.67 — 24 Dec 2026

- **The AI work box has proper columns.** They keep their width whatever is in them, and the reason for a refusal has a row of
  its own, in the provider's words and not in code.
- **The TV guides box says how often each guide is checked**, when it was last read, and why the last check failed. Two guides
  of the same name are told apart, and no address is printed.
- The channel count and the sports picture checks read rightly.
- Premier Sports' own schedule names its matches, so that the televisions' Sports guide can.
- A guide listed twice for one provider goes by itself once your main television has the app of 24 December 2026.

## 0.2.66 — 24 Dec 2026

- **Advert breaks are marked in recordings.** Each recording is looked through once, soon after it finishes, and the ones you
  already have are done one at a time. The television then offers to skip each break. The recording itself is not changed.
  The Overview says how many breaks were marked, or why none were.
- **Advert breaks are found in a paused channel**, so that a television watching from behind can skip them too.
- **Adverts are found on an aerial's HD channels.** Their sound comes in a form the Companion could not read before, so
  downloads and recordings of them were left alone.
- **The first advert is no longer missed** when a programme fades out into a long silence before its break.
- Televisions need the app of 24 December 2026 to offer the skip.

## 0.2.65 — 24 Dec 2026

- **Home Assistant's backup no longer fails because a channel was paused.** The hour that is kept of a paused channel is
  written and deleted all the time, and a file deleted while the backup was copying it ended the Companion's part of the
  backup. Those files, and others still being written, are now left out. Your recordings, pairing and settings are still
  in the backup.

## 0.2.64 — 24 Dec 2026

- **Automatic updates wait for recordings.** While something is being recorded or downloaded, or a recording is due
  within half an hour, the Companion switches off its own Auto update, and switches it back on afterwards. Its own
  updates were what cut recordings: restarting Home Assistant itself does not stop them.
- **Home Assistant shows when not to restart.** The new sensor `binary_sensor.aurelis_companion_recording` is on while
  a restart would cut a recording, and says what is being recorded and until when. If an update for the computer or the
  Companion is waiting at the time, a notification asks you to leave it until the recording has finished. A restart you
  start yourself cannot be refused; the recording is picked up again afterwards, with a gap.
- **Televisions play live channels straight from your provider.** The Companion takes a channel over only when it is paused, and
  keeps it from there. A second television on a channel shares the first one's connection only if that channel already comes
  through the Companion; otherwise it uses a connection of its own. Televisions need the app of 24 December 2026.
- **A channel you have left is let go of at once.** When a television closed its stream a moment before saying so, the Companion
  held the provider's line, or the aerial tuner, for three seconds more, and the next thing to ask for it could be refused.
- **Groq's default model is now `openai/gpt-oss-120b`, the production model, not `qwen/qwen3.8-27b`.** Both are free at 100 requests a day, but Groq labels Qwen a Preview model and may withdraw it. The board recommends gpt-oss first and keeps Qwen as the preview upgrade.

## 0.2.63 — 23 Dec 2026

- **Live channels can be paused and rewound.** While a television shows a channel through the Companion, the last hour
  of it is kept on this machine's disk. Pause it, go back, and carry on from there, without asking your provider for
  anything more. How long is kept is the `timeshift_minutes` option. Televisions need the app of 23 December 2026 or
  later, and it can be switched off on each of them in Settings, Recordings.
- **Televisions watching the same channel share one connection to your provider.** The Companion was refusing every
  television that asked, because of a fault in how it checked their requests.
- A television that goes to another channel gives up the last one's connection before the next is opened, so an
  account that allows one connection is enough. One that has gone away while paused is let go of too.
- What is kept is removed as soon as nobody is watching the channel. It never uses the last of the disk, and it is not
  offered on a machine that runs from an SD card, which writing all day would wear out.
- The Overview says how far back each shared channel can be gone.

## 0.2.62 — 23 Dec 2026

- **Every channel has a list to choose its TV guide from**, on the Channels page and in the Spreadsheet view. Type
  part of a name to search every listing your guides hold; each one shows what is on now, so you can check it before
  you choose. It takes the place of the small box you had to type a guide's code into.
- **What you change on the Channels pages reaches the televisions straight away**, instead of at their next guide
  update. Televisions need the app of 23 December 2026 or later for this and for the guide list.
- **Adverts are taken out of downloaded programmes**, along with what came before the programme and after it. The
  Overview says what was done with each: how many breaks went, how much came off either end and how long it runs now,
  or why it was left as it came. Nothing is cut that is not certain, so a sponsor's clip or a trailer may stay. The
  picture and sound are not touched. Downloads you already have are done too, once each, when nobody is watching them.
- **The televisions' own recordings are on the Overview, and can be deleted from there.** Under Recordings you
  now see what each television has recorded, on its own drives and on your network folder. One on a network
  folder is shown once, however many televisions list it.
- Delete asks you first. The television that keeps the recording then deletes it, at its next check-in: within a
  minute or so while it is switched on, or when it is next on. Until then the row says "Being deleted" and has a
  Don't delete button. If the television could not do it, the row says why.
- The Companion does not open the drives or the network folder itself, and is never given the folder's login.
  The televisions need the app of 23 December 2026 or later.
- The Companion no longer asks TNT Sports for its schedule. TNT's website refuses it, and the televisions read
  that one page themselves. It has gone from the list under Pictures.
- **DAZN and HBO Max are read for their match pictures**, once for the house, when a television has a match to show.
  Both are on the list under Pictures.

## 0.2.61 — 23 Dec 2026

- **The Companion's pages are laid out afresh.** The first one is now the Overview: whether it is working and
  what it is doing, anything that needs you, then recordings, televisions, AI work, switches, guides and
  pictures, each in its own place. Every page has the same bar across the top, and all of them suit a phone and
  a dark or light screen.
- Recordings come in three groups, under way, to come and finished, with a bar showing how far each has got
  and a plain reason when one is short or failed.
- The Overview keeps itself up to date while it is open, and says so when the Companion has stopped answering.
- AI work is counted by desk (TV Times, Sports Edition, the critics) instead of listed piece by piece, and the
  hundreds of Betfair and AI lines in the activity list are one line each. Everything is still there to open.
- **Diagnostics works.** Its page had always been empty, and the check behind it called three good TV guides
  missing, so it said "unhealthy" when nothing was wrong.
- The two catch-up switches say what they do: off stops it on every television, on leaves each to its own setting.

## 0.2.60 — 23 Dec 2026

- When one provider is down, a download goes straight to the next one that has the programme. It used to spend
  40 seconds on the first.
- A programme that has only just finished is given time: if only part of it is there, the download waits and
  comes back for the rest, for up to two hours, before it is called Partial.

## 0.2.59 — 23 Dec 2026

- A download keeps trying for a day, once an hour, when your provider's server is down. It gave up after two
  hours, which one bad night was enough to use up.
- What a waiting download says is in plain words: "the provider's server is not answering".

## 0.2.58 — 22 Dec 2026

- **Downloads.** "Download" on a finished programme on a television fetches the whole of it from your
  provider's catch-up into Recordings, with nothing playing. One at a time, as fast as the provider sends,
  or at 5 MB a second while a television is watching something.
- A download borrows a spare connection only. It hands it back as soon as a television asks for one or a
  recording is about to start, and carries on from where it was. A restart does not lose it either.
- What arrives is measured by the stream's own clock. If the provider holds only part of the programme it is
  marked Partial, with how many minutes came.
- A download never makes room for itself: it is refused, with the reason, if it would leave less than 3 GB
  spare, so it cannot cause an older recording to be deleted.

## 0.2.57 — 22 Dec 2026

- A recording that is under way when the Companion restarts, for an update or a power cut, now carries on
  afterwards in the same file. Before this it stopped there, and said "Recording" from then on. If the
  programme has ended by the time the Companion is back, the recording is kept and marked Partial, with
  how much is missing.
- TNT Sports' website turns the Companion away, so its pictures are not read here after all. The
  "Broadcasters' pictures" section of this page says so.

## 0.2.56 — 22 Dec 2026

- Pictures are made to the size of the card before they are sent. A television used to be handed the whole
  photograph and shrink it itself. Four are made at once.
- TNT Sports', Premier Sports' and Sky Sports' own pages are read here, once for the house, instead of by
  each television. Radio Times is read as well, which gives BBC, ITV and most other channels a picture of
  the very programme, and says which programmes it recommends tonight.
- The evening's pictures are fetched ahead of time, for the channels your televisions show.
- A picture that was slow to arrive was thrown away when the television stopped waiting for it, so it was
  fetched from the start every time. It is now kept for whoever asks next.
- A site that refuses is left alone for hours, and this page says which and why. The televisions still draw
  the cards themselves.

## 0.2.55 — 22 Dec 2026

- What each person watches is now known on every television. Each one kept its own record, so somebody
  who watches mostly in one room was a stranger in the others. The Companion keeps the last 90 days by
  profile and gives each television what the others saw. It stays in your home, no AI is shown it,
  deleting a profile takes its viewing out of every television, and unpairing empties it.
- Fixed: with the Home Assistant address left blank in the options, the Companion used the blank instead
  of finding Home Assistant itself, so what the televisions were playing never reached it.

## 0.2.54 — 22 Dec 2026

- Fact checks no longer wait behind the writing. The Companion ran one AI job at a time, so a check that
  takes a second stood in line behind columns that take up to a minute each, and most answers reached
  the televisions after the page had printed. Checks now have a queue of their own, looked at every two
  seconds.

## 0.2.53 — 22 Dec 2026

- The Companion now writes the paid pieces of the Sports Edition too. The free AI providers are asked
  first and given time to answer; only when a piece is at its press and none has, a paid provider
  writes it, here instead of on a television. The limit of 10 paid pieces an edition is unchanged, and
  every other job still waits three hours for a free answer before it may pay.

## 0.2.52 — 19 Dec 2026

- Companion 0.2.52 compiles The Week Ahead from eligible listings supplied by a paired TV. It sorts listings, removes duplicate times, prioritises films with reviews and serves the finished issue to the household. Requires a TV build with magazine handoff.

## 0.2.51 — 17 Dec 2026
- Cohere is asked for no more than it can write (8,000 tokens). Asking for more made it refuse
  every request with HTTP 400.
- The status page lists each AI provider's latest refusal, in the provider's own words, so a
  provider that keeps refusing says why.
- A provider that does not reply is logged with the reason (timed out, could not connect).

## 0.2.50 — 17 Dec 2026
- Every free AI provider gets asked. A free provider that is busy or does not reply now hands the
  question to the next free one straight away, instead of being asked again first. OpenRouter
  timing out had been ending each round, so GLM, Cohere and Cloudflare were tried once in a day.
  Waiting and asking again is kept for when only paid providers are left.

## 0.2.49 — 16 Dec 2026
- Televisions can show where recordings are kept: a new `/v1/dvr/places` route lists each place with
  its folder, disk size, space used and free, limit and recordings, and why a place cannot be used.

## 0.2.48 — 16 Dec 2026
- Recordings switch place when one runs short. A place is chosen with room for the whole recording
  (about 4 GB an hour), and checked again just before it starts. If a place runs low or reaches its
  limit while recording, the rest goes to another place with room, and the pieces are joined into one
  file when the recording ends. With extra places set, a full Companion disk no longer refuses new
  recordings that another place can take.

## 0.2.47 — 16 Dec 2026
- A size limit for recordings: set `recording_max_gb` to cap how much each recordings place may hold
  (`0` = no limit). A full place is passed over, and when every place is full a new recording is refused
  and says why. The Recording storage table shows each place's limit.

## 0.2.46 — 16 Dec 2026
- Recordings can be kept in more than one place. Add a USB drive or network folder in Home Assistant
  (Settings → System → Storage), then list its folder under `recording_dirs`. Each new recording goes to
  the place with the most free space. The status page has a new Recording storage table showing every
  place, its free space and recordings, and why a place cannot be used.

## 0.2.45 — 16 Dec 2026
- A free AI provider that answers "rate limited" now hands the job straight to the next free provider
  in the television's order, in the same pass, instead of waiting 30 seconds or more to ask it again.
  Waiting is kept for when only a paid provider is left.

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
