# Feedback

Anybody can write a problem or an idea in Swath, with pictures and videos, without an account anywhere.

## What the person sees

- "Report a problem" and "Suggest an idea" open a window: "What went wrong?" or "What do you miss?", a text box, "Add a picture or video" (or Ctrl+V), then "Your words are public on GitHub. Your files are not." and "Swath adds its version and that of Windows, nothing else.", Cancel and Send.
- After it: "Thank you", "Number 12 on the list of problems. You can see there when it is fixed.", "See it on GitHub" and "Done".
- When it does not work, the window says why, and the text and the files stay.

## How it works

- Swath sends to a small service in `service/`, which runs at Vercel for free. It signs in to GitHub as two GitHub Apps of the owner: one may only write entries for `swath`, the other only files into `swath-files`. One app for both could also change the code and the releases of Swath. The keys are only at Vercel, never in Swath and never in the code.
- A file goes in parts of 4 MB to `/api/part`, because Vercel takes 4.5 MB at once. Then the text goes to `/api/send`, which puts the parts together, looks at the first bytes (pictures and videos only, whatever the name says) and makes an entry with the label `bug` or `enhancement`.
- The text can only be read: no pictures, no links to click, no `@name` that calls somebody, no `#12` that shows up in another entry.
- The same words twice within an hour are one entry: the answer to the first try got lost, and the person pressed "Try again".
- What goes wrong inside is in the log at Vercel. The person only reads "The server has a problem. Try again later."

## What is public and what is private

- Public, in `faisalsk0852/swath`: the text, the version of Swath and Windows, and how many files there are. Everybody sees what is fixed and what others miss.
- Private, in `faisalsk0852/swath-files`: the pictures and videos. A screenshot often shows more than people think, such as names, mails or folders. The entry has a link to each, and others get a 404 page.
- Names of files never leave the PC. The service writes no address of a person into the entry or its own log. Vercel sees the address, as every server does.

## Limits

- 5000 letters, 3 files, 25 MB each: png, jpg, gif, webp, mp4, m4v, mov, webm, mkv.
- 10 entries and 100 parts an hour from one address, 30 entries an hour from all people together. Each running copy of the service counts addresses for itself, so the first two are not exact.
- Vercel's free plan is for things that earn no money, and takes 10 GB a month. That is about 130 entries with three full videos. Above that it stops the service, for up to 30 days, and it has to be turned on again by hand.
- GitHub wants less than 5 GB in `swath-files`. When it is full, delete it, make it again (step 1) and choose it again for the second app (step 2, "Install App"). Links in old entries then lead nowhere.
- When somebody floods the service: Vercel, the project, "Firewall", "Configure", "New Rule", "Request Path" starts with `/api/`, "Rate Limit". One such rule is free.

## Setting it up once

**1. The private place for files**

1. Open <https://github.com/new?name=swath-files&visibility=private>. "Private" has to be chosen.
2. Turn on "Add a README". Without a first file GitHub refuses the parts.
3. "Create repository".

**2. Two GitHub Apps**

The first one writes the entries:

1. Open <https://github.com/settings/apps/new?name=swath-feedback&url=https://github.com/faisalsk0852/swath&public=false&webhook_active=false&issues=write>. All is filled in. When the name is taken, choose another: it stands beside each entry as the one who wrote it.
2. Below "Permissions" there has to be "Read & write" at "Issues" and nowhere else, except "Read-only" at "Metadata". "Webhook" has to be off. Then "Create GitHub App".
3. Write down the "App ID" near the top of the next page. It is a short number, and it is `ENTRIES_APP`. (The number in the address of the page after step 5 is another one.)
4. On the left "Key pairs", then "New key". A file that ends with `.pem` arrives. Its text is `ENTRIES_KEY`. Send it to nobody and keep it out of the folder of Swath.
5. On the left "Install App", "Install", "Only select repositories", choose `swath` and nothing else, "Install".

The second one keeps the pictures and videos. The same five steps, with three differences:

- Open <https://github.com/settings/apps/new?name=swath-feedback-files&url=https://github.com/faisalsk0852/swath&public=false&webhook_active=false&contents=write>. "Read & write" stands at "Contents" instead of "Issues".
- Its number is `FILES_APP`, and its key is `FILES_KEY`.
- Install it for `swath-files` and nothing else. Never for `swath`.

**3. Vercel**

1. Open <https://vercel.com/new>, sign in with GitHub, and choose "Import" beside `swath`. When it is not there, let Vercel see that repository.
2. "Root Directory": "Edit", choose `service`.
3. "Environment Variables", all four of the type "Secret" where Vercel asks for it: `ENTRIES_APP` and `FILES_APP` with the numbers, `ENTRIES_KEY` and `FILES_KEY` with all of the text of the `.pem` files (open them with Notepad, Ctrl+A, Ctrl+C), with the lines `BEGIN` and `END`.
4. "Deploy". The address is the short one below "Domains", which ends with `.vercel.app` and has no random letters in it. The long ones can ask strangers to sign in.
5. That address goes into `SERVICE` in `app/src/feedback.rs`, without a `/` at the end. Since 2026-12-25 it is `https://swath-service.vercel.app`.

**4. Does it work?**

1. Open PowerShell and send this, with your address in it:

   ```powershell
   Invoke-RestMethod https://YOUR-ADDRESS.vercel.app/api/send -Method Post -ContentType application/json -Body '{"kind":"idea","text":"A test","swath":"0.1.4","windows":"10.0.26300"}'
   ```

   It answers with a number and an address, and the entry is there. Close it.
2. Then send one with a picture from Swath. The link in the entry opens the picture for you, and a 404 page in a private window.
3. When it fails: Vercel, the project, "Logs" (they stay for an hour). "GitHub says 401": the number or the key is wrong. "404": an app is not installed, or for the wrong repository. "409": `swath-files` is empty, see step 1. "403": GitHub wants a pause, or a permission is missing.
4. Whoever changes a variable at Vercel has to choose "Redeploy" after it.

**5. Knowing about new entries**

GitHub tells you about each new entry, also those that the app makes, while you watch `swath`: "Watch", "All Activity" (on by itself for your own repositories). By mail or not: <https://github.com/settings/notifications>.

## When a key leaks

With the first key somebody can write, change and close entries of `swath`. With the second one they can read and delete what people attached. Neither opens the code or the releases.

1. <https://github.com/settings/apps>, "Edit", "Key pairs": "New key", then "Delete" beside the old one. A pass made with the old one can work for one more hour.
2. Vercel, the project, "Environment Variables": the new text, then "Redeploy".

Vercel asks before it runs the code of a pull request from a stranger. Say yes only after reading it: that code could read the keys.
