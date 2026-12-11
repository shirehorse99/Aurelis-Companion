# Changelog

Newest first. Home Assistant shows this on the add-on's page and when an update is offered.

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
