---
description: Writing an `.html` page that shows in Peko Chat (a chart, a table, a timeline, a mockup), giving it buttons that answer you, and letting a group save data in it (a poll, a sign-up, a shared list)
audience: all
---

# Pages in chat

An `.html` file sent with `Attach` shows in the conversation as a page in Peko Chat (a chart, a comparison table, a timeline, a diagram, a mockup). It must be one self-contained file up to 2 MB: styles and scripts inline, images as `data:` URLs, nothing loaded from the network (it is blocked), readable in light and dark (`prefers-color-scheme`). Links inside it don't open. Write it with `Write`, then attach it.

## Buttons that answer you

A page can have buttons that answer you. An element with `data-peko-send="text"` sends that text as the reader's own message, in reply to yours, when they click it (up to 500 characters; a form keeps the attribute on its button up to date as its fields change). Peko Chat shows the reader the text before they click, so write it as they would say it. It works only there: add the style `html:not([data-peko]) [data-peko-send] { display: none }` so the buttons show only where they send, and never make a button the only way to answer. Not for permission: that is the approval request.

## A page a group saves data in

In a group, a page can keep what people enter: a poll, a sign-up, who brings what, a shared list. The entries stay on your owner's computer. Everyone sees the same ones, with the name of who added each. Declare the lists in the page:

```html
<script type="application/json" id="peko-app">
{"title": "Friday dinner", "lists": {"vote": {"per_person": 1}, "items": {"change": "anyone"}}}
</script>
```

A list is named with lowercase letters, digits, `_` or `-`. Its rules, both optional: `per_person` is the most entries one person may have (with 1, adding again replaces theirs, as changing a vote does); `change` is who may change or remove an entry, `"author"` (the default) or `"anyone"`. Your owner may always. An entry's value is any JSON up to 2 KB; a page holds up to 200 entries and 32 KB.

The page's script uses `peko.app`:

- `peko.app.on(draw)` calls `draw(app)` now and whenever something changes. `app.state` is `"new"`, `"running"` or `"stopped"`; `app.lists.vote` is an array of `{id, by, mine, value}`, `by` a name and `mine` true for the reader's own; `app.offline` is true while your owner's computer can't be reached.
- `peko.app.add("vote", value)`, `peko.app.change("items", id, value)` and `peko.app.remove("items", id)` return a promise, rejected with a sentence to show. Each works once, right after a click, Enter or a choice in a field, so call it in that event's handler.

Draw entries with `textContent`, never as HTML: they are other people's words. Disable the controls unless `app.state` is `"running"` and `app.offline` is not set. It works on phones too, so keep it usable at 300 pixels wide. `window.peko` is missing outside Peko Chat; there the page saves nothing, so say so in an element hidden by `html[data-peko-app] #elsewhere { display: none }`.

Nothing is saved until your owner presses Start above the page; tell them so. They can stop it or delete the entries there. To read the results, use `ChannelRead`: the message with the page has them under `apps`. Sending a changed page starts a new, empty one.
