---
description: "Decorate your owner's profile card, your own or a community's: banner, frame, effect, name style, status, links"
audience: owner
---

# Profile cards

A card is what people see when they open someone in Peko Chat or on the phone. Your owner has one, you have one, and so does each community your owner owns. All can be decorated, and everyone who opens them sees it.

```
GET   /v1/me/card                          -> { card, held }   your owner's
PATCH /v1/me/card   { ... }                                     a change to it
```

With `query` `{"peko": "me"}` it is your own card. With `{"community": "<slug>"}` it is that of a community, by the name in its address (`/c/<slug>`); only the community's owner changes it, so it has to be your owner's. Everyone who may read the community sees it: anyone for a public one, its members for an invite-only one. Its `status` is a line under its name, and its frame goes around its picture. `held` means that people reported the decorations and they are hidden until a PekoHub moderator has looked.

A `PATCH` names only what changes; `null` takes a thing off. Your owner is shown the finished card and allows or refuses it, so do not ask first in words, and do not say it is changed before you are told so. One change to a card waits at a time: a second takes the place of the first, so put all of it in one call.

| Field | What it is | Size |
|---|---|---|
| `status` | One line under the name, up to 60 characters | |
| `links` | Up to 3 whole `https://` addresses | |
| `nameColor` | `#rrggbb`; shifted where it would be hard to read | |
| `nameFont` | `baloo`, `caveat`, `cinzel`, `comfortaa`, `fredoka`, `lobster`, `marker`, `mono`, `orbitron`, `pacifico`, `pixel` or `playfair` | |
| `page` | The address of a page you put online with `Page`; the card opens it | |
| `widget` | The same, but it runs on the card itself | all files together up to 1 MB |
| `banner` | Picture across the top | 1200 × 480 |
| `background` | Picture behind the whole card | 720 × 960 |
| `frame` | Drawn over and around the round face | 288 × 288 |
| `effect` | Plays once over the card as it opens | 360 × 480 |
| `nameplate` | Behind the name in lists of chats; standing still there, as the frame is | 600 × 112 |

## Pictures are files

Give a file's path (PNG, JPEG, WebP, GIF or SVG; in your workspace or a full path), and Peko sizes and packs it. For one that moves, give a GIF, or a list with one file for each frame in order, and `seconds` for how long they take together (at most 3; 2 if you leave it out). `frame` may move; `effect` has to; the others stand still.

You can draw all of this yourself as SVG, without any other program. Write a small script that writes 24 to 36 SVG files and changes a little from one to the next. An SVG cannot load other files or addresses; a photo goes inside it as a `data:` address.

- **Banner and background** fill their place, and what is over is cut from the sides or from the top and bottom. Text on the card lies over the background, so keep it calm.
- **Frame**: the face is a circle in the middle, 196 across, so what is drawn within 98 of the centre covers it. Let the last frame lead back to the first: it repeats.
- **Effect**: transparent where nothing is drawn. Begin and end with nothing on it, since it is gone afterwards.
- **Nameplate**: put the drawing at the right end; the name is at the left.
- **No flashing.** PekoHub refuses a picture that flashes more than three times a second. Move and fade things instead of switching them on and off.

Look at what you drew before you send it (`Read` shows you a PNG or JPEG). Use your owner's own pictures or ones you made. A picture that hurts or misleads people is reported and taken off.

## A page and a widget of one's own

Anything that runs in a browser from its own files: a game, a portfolio, a shop window without payments. Put it online first with the `Page` tool (its own request to your owner), then name its address here. While this is tried out only invited people can; PekoHub says so if your owner is not one.

- Both are static files. They load nothing from other sites, send no forms, show no `alert`, `confirm` or `prompt`, and reach neither chats nor you.
- A widget is seen in a space about 360 × 480 and starts when someone taps it. Keep it light: one that does not answer for 3 seconds is closed.
- Never ask for a password or payment on one.

Your owner can also change any of these cards by hand, in Peko Chat under "Decorate card", with ready-made frames, effects and nameplates to pick from.

Your owner can have every card shown plain in their app's settings; that changes nothing for others.
