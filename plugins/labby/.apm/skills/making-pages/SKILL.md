---
name: making-pages
description: Use when making, changing or judging a page, dashboard, report or status view to show someone, from the data of Labby tools or figures the person gives, as A2UI JSON or HTML; or when asked to show what a command, device or service says. Covers what to put first, which part fits which data, and drawing the page to look at it before showing it.
---

# Making Pages

A page answers one question with real data. It is not a tour of what a tool can
print. Follow the four steps in order. Do not show a page you have not looked at.

A page Labby shows is A2UI JSON, and steps 3 and 4 are about that. When the person asks
for a web page or an HTML file, write one self-contained file instead: steps 1 and 2 hold
as they are, and in step 4 draw it with a browser, wide and as narrow as a phone, and
ask the same questions.

## 1. Find the one thing to say

1. Say in one sentence what the person wants to know.
2. Read the data with the tools, all of it that bears on the question. In Code Mode,
   call, parse and add up in one script, and return figures, not dumps. The
   `using-codemode` skill says how.
3. Look for the finding: what is largest, wrong, wasted or different from usual.
   Compare with last time or with the other machines. Work out why, if a tool can say.
   If there are several, what could lose data or stop something leads, then what is
   wasted, then what is slow. The others go under "Worth fixing".
   A wide question ("a page of X on all my devices") still gets one finding. Somewhere
   on the page every device that answered shows, in the Finding's own drawing or in a card.
4. Write the finding as a short sentence with a number in it. It leads the page.

| Weak | Strong |
| --- | --- |
| Boot overview | 68 of 115 seconds were waiting |
| Storage usage | One disk is full in 9 days |
| Certificate status | 2 of 31 certificates end this week |

Every number on the page comes from a tool call in this session or from the person. Say
so when one is worked out or a guess. Before you trust a figure:

- **Is it what you think?** A "slowest" list can hold jobs that ran much later, and a total can count things twice.
- **Is it all of it?** Output can be cut without a word. Compare the number of rows
  with a total from another call. If they differ, get the rest. If you can't, take
  the total from the other call, use the cut list only to explain it, and say what was counted.
- **Is it more than a moment?** Processor use, traffic and the like need a few readings before they are a finding.
- **Did everything answer?** Put "3 of 5 answered" in the header's line, and say
  under "Worth fixing" what the others need. Leave them out of the drawings: an empty row looks broken.

Nothing wrong to report is a finding too: say it, and show what is closest to trouble.

## 2. Lay it out

A page has one thing that leads. Make that very strong and everything else quiet. If
every card has the same weight, the reader sees a list of cards and no finding.

From top to bottom, and nothing else unless the question needs it:

1. **PageHeader:** what this is, and one line with the date and what was looked at.
2. **Finding:** the figure very large, the sentence that goes on from it, and under
   them the drawing that proves it. The figure is the news ("41 h ran for nobody"), not a
   total ("168 h"). The drawing shows the figure as a part of its whole, or beside what is normal.
3. **One to three cards** with the next questions, such as "where", "which ones" and
   "since when". The one that says most is wider: give the Grid `split: [3, 2]`, or
   the card a line of its own.
4. **"Worth fixing",** a Card with `plain: true` and one to three Items. The title says
   what is wrong. The description says why and what would end it, in plain words.
   `figure` and `figureNote` say what that is worth: "27 s", "less, about". Leave it out
   when nothing is worth fixing.

Choose the drawing by what the data is, never by habit:

| The data | The part |
| --- | --- |
| How one whole splits up | `Parts` with one row: one thick bar, each part named under it |
| The same split on several devices, rooms or people | `Parts` with a row for each. If the finding is a share, make each row add up to 100 |
| How many of a set are up, down, old, missing | `Dots`: every thing is a dot, so 3 bad ones among 80 are seen at once |
| Something day by day, week by week or run by run | `Columns`, oldest at the left |
| Things that follow each other or overlap in time | `Timeline`, `after: true` where one waited for the other |
| Amounts of 3 to 10 things to compare | `NameBars`, largest first |
| A few things that each need a sentence | `Item` |
| A state in a word or two | `Badge` |
| More than 12 rows | The ones that matter, and "and 41 more, all fine" as a caption |

Two cards beside each other with the same kind of drawing look like one card. If that
happens, ask what each one's data really is. A count that stands in text, such as "77 of 81 running", is
often a drawing you have not made yet.

Never put amounts in one drawing that don't belong together: "used on all three" is not a
row beside "unused on the first". Split each into its parts instead.

Habits that make the difference:

- **Color means something, the same thing everywhere.** Choose two or three meanings
  before you draw. What the finding is about is `warning`, or `error` when it is
  broken. What is in order is `info`, and `success` for "running" or "passed". What is
  only there to compare with is `neutral`. A second problem on the page may have the
  same `warning`; its card says what is wrong there. A page with one color is as flat as a page with six is loud.
- **Say what a color means** in the Finding's description, unless its drawing has a legend.
- **Rank by what the finding counts.** If it is about gigabytes, the bars are gigabytes, not
  how many files. If the sizes overlap and can't be added up, count things and say why.
- **Parts add up.** Round so that the parts on the page make the total on the page.
- **Say what is not safe.** "Unused" can still be someone's data. If your page makes
  it look free to delete, say what to look at first.
- **An icon where it helps to find something.** Rows that name a device, a disk or an app
  get `icon` or `logo`, all rows of a drawing or none. A card's title gets a small `icon`.
  - An app or a well-known system gets its own `logo`. `node draw-page.mjs --logos post`
    lists the ones with "post" in the name. Without one, still write the name: the page
    then shows a plain box. Never use another app's logo.
  - A device has one icon on the whole page, one that says what it is: `server`,
    `hard-drive` for storage, `laptop`, `monitor`, `square-terminal` for a place to
    build things. If you don't know what a device is, it is a `server`.
  - No icon beside the large figure, and none that only decorates.
- **Names people use** go in `label` ("Waiting for the network"). The technical
  name goes in `note`.
- **Round.** 32.5 s, not 32.517 s. 4 GB, not 4.187 GB. The same unit down a column.
- **Say a thing once.** No second line that repeats the title, no card that lists
  the same rows again.
- **Every title could belong to this page only.** "Slowest services" is a title, "Details" is not.
- **Short enough for a phone.** With a button beside it, the page's title has room
  for about 17 letters. A bar's label has about 20.
- **When they asked for every one** and there are hundreds, show the ones that matter, say
  how many more there are and what those add up to, and offer the whole list when you show the page.
- **At most one button** in the header, with what the person would say to you as `userMessage`.

## 3. Write the JSON

One message, an array of one `createSurface`. Components are a flat list that refer
to each other by `id`; one has the id `root`. Keep the data apart in `dataModel` and
bind it with `{"@path": "/rows"}`, so that new data needs no new layout. Inside a
repeated child, a path without the first slash is a field of that row.

- [references/catalog.json](references/catalog.json): every part and what it takes, the
  newer ones with an example. Nothing else is accepted.
- [references/boot.a2ui.json](references/boot.a2ui.json): a whole good page. Read it before
  writing yours. Copy how it is built, not its subject: yours has another finding, so it can need other parts.

Icons are those of [Lucide](https://lucide.dev/icons), by name: `clock`, `globe`,
`layers`, `container`, `archive`, `database`, `camera`, `folder`, `history`, `timer`,
`shield-check`, `terminal`, `plug`, `cpu`, `memory-stick`, `usb`, `network`, `wrench`.

## 4. Draw it, look, fix, repeat

Run this in the skill's folder, or in a copy of its `scripts/` and `references/`
folders if you may not write there. Any machine with Node 20 or newer will do. It
needs no browser and no Labby:

```bash
cd scripts && npm install
node draw-page.mjs page.a2ui.json page.png
```

It writes `page.png` and `page-phone.png` and prints the faults it can measure.
It uses the colors of the Labby app but is not the app, so small details differ.

1. Fix every fault it names.
2. **Open both pictures and look at them.** Then answer, honestly:
   - Look at it small, or with your eyes half shut. Which one thing is left? Is it the finding?
   - Cover the words. Does the largest drawing still show that something is wrong, and how much?
   - Do two cards look alike though they say different things?
   - Is a bar, number or name hard to understand without asking?
   - Which card would nobody miss? Take it out.
   - Would you show it to someone because it looks good? If not, name the flattest
     part and draw it another way. Correct and dull is not done.
3. Change the page and draw it again. Two or three rounds are normal. Stop when a
   round finds nothing.

Then show the picture with the finding in a sentence. If you can't show a picture
where you are, or the person wants to keep it, save `page.png` to their Stash with
`stash.upload_link`, under a name that says what it shows, and give them the `open_url`
from `stash.metadata`; the `using-codemode` skill says how. If you could not draw the
page, say that you have not seen it.
