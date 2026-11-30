# Mail

RAST Mail is email on your own domain, in a Gmail-like window:

- **Personal addresses.** Every account gets `username@<domain>` by itself.
- **Shared addresses.** An administrator makes a shared address such as `dev@<domain>` and gives it to accounts and groups.
- **Several addresses at once.** An account sees all the addresses it holds side by side, and sends from any of them.
- **Mail between your own addresses** stays on the server.
- **Mail from outside** arrives through Cloudflare Email Routing.
- **Mail to outside** leaves through Cloudflare Email Sending, or any other SMTP server.

Everything is set up in **Control Panel → Mail** (administrators).

## 1. Domain

Click **Set domain** on the Domain tile and enter the domain, for example `example.com`. RAST suggests the domain of `public_url` without its first label: `desktop.example.com` suggests `example.com`.

Every active account then has `username@example.com`. New accounts get theirs when they first open Mail, or when their first message arrives.

## 2. Receiving (Cloudflare Email Routing → Worker → RAST)

The domain's DNS must be on Cloudflare, with Email Routing turned on: Cloudflare adds the MX records. A small Email Worker passes each message to RAST at `POST <public_url>/api/mail/inbound`, signed with a secret only the two of them know.

**Set up → Receiving** walks through it:

1. **Make a secret.** It is shown once. Making a new one stops mail until the Worker has the new secret.
2. **Create the Worker.** In Cloudflare, go to **Workers & Pages → Create → Worker**, paste the code RAST shows, and deploy.
3. **Add the variables.** In the Worker's **Settings → Variables and Secrets**, add:
   - `RAST_MAIL_URL` (text): the address RAST shows.
   - `RAST_MAIL_SECRET` (type *Secret*): the secret from step 1.
4. **Route the mail.** In **Email → Email Routing → Routing rules**, send the catch-all address to the Worker, or only the addresses you want. Addresses with a rule of their own (a forward to another inbox, for example) keep that rule. Cloudflare checks the specific rules before the catch-all.

What RAST does with each message the Worker posts:

- **Unknown or turned-off address:** RAST answers `404`, and the Worker refuses the message, so the sender gets a bounce.
- **Failed DMARC check:** a message that Cloudflare marks `dmarc=fail` goes to Spam.
- **Status:** the Receiving tile shows when the last message arrived, or why the last one was refused.

The public address must reach RAST without a sign-in page in front of it. If Cloudflare Access protects the RAST site, add a bypass rule for `/api/mail/inbound`. The signature is what protects that path.

## 3. Sending

**Set up → Sending** offers two choices.

**Cloudflare** (`smtp.mx.cloudflare.net:465`, user `api_token`):

1. Onboard the domain in **Cloudflare → Email Service → Email Sending**. Cloudflare adds the DKIM, SPF and bounce records.
2. Create an API token with **Email Sending: Edit**.
3. Paste the token into RAST.

Free Workers plans send only to verified addresses. Sending to anyone needs Workers Paid, which includes 3,000 messages a month.

**Other SMTP server:** enter the host, port, security (TLS on 465, STARTTLS on 587, or none), user name and password.

After saving, use **Test**: RAST signs in to the server. Enter an address as well, and RAST sends a short message there from your own address.

The domain's SPF record must allow the service you send through, for example `include:_spf.mx.cloudflare.net` for Cloudflare.

Without a sending service, mail still works between the server's own addresses. Mail to other domains is refused with a note pointing to Control Panel → Mail.

## Addresses

The **Addresses** list shows every address with who holds it, its number of messages, and an on/off switch:

- **Shared address.** Choose the part before `@`, a name for the `From` line (such as *Dev Team*), and the accounts and groups that hold it. Everyone holding it sees the same mailbox, with the same read and starred state. Mail they send says who wrote it.
- **Turning an address off.** It disappears from Mail, and new mail to it is refused. Its messages stay until the address is deleted.
- **Deleting an address.** Only shared addresses, and personal ones whose account is gone, can be deleted. Deleting removes the address and all its mail.

The part before `@` can use letters, digits, dots, dashes and underscores. A shared address cannot take an account's username.

## Using Mail

- **Folders:** Inbox, Starred, Sent, Drafts, All mail, Spam and Trash. **Mailboxes** filters by address.
- **Conversations:** replies thread together by their `In-Reply-To` and `References` headers, or failing that by a `Re:` subject seen in the last 45 days.
- **Search** understands `from:`, `to:`, `subject:`, `has:attachment`, `is:unread`, `is:read`, `is:starred`, `before:YYYY-MM-DD`, `after:YYYY-MM-DD` and plain words.
- **Compose** keeps a draft while you type. It handles Cc and Bcc, attachments (dropped or picked, 25 MB together) and simple formatting. Replies quote the original; forwards take its attachments along.
- **HTML mail** shows in a sandboxed frame. Scripts never run, and pictures from the web stay hidden until you choose **Show pictures**. Pictures inside the message show right away.
- **New mail** to the Inbox raises a notification for everyone holding the address.
- **Retrying:** a message that could not be sent shows **Not sent** with the reason and a **Send again** button.

## Storage and backups

| What | Where |
| --- | --- |
| Raw messages | `<data_dir>/mail/<address id>/<yyyymm>/*.eml` (mode 0600) |
| Lists, search text and state | the database (`mail_*` tables) |
| Compose attachments | `<data_dir>/mail/uploads/<account id>/` until they are sent; those a week old that no draft keeps are swept at start |

A backup with the `users` scope contains the messages under `users/mail/`. See [OPERATIONS.md](OPERATIONS.md#restoring-user-files-from-an-archive) to restore them.

## Audit

The audit log records these actions:

| Action | When |
| --- | --- |
| `mail.send` | Every message sent: the address and how many recipients, without the subject or text |
| `mail.domain` | Settings change |
| `mail.smtp` | Settings change |
| `mail.inbound_secret` | Settings change |
| `mail.address.create` | Address change |
| `mail.address.update` | Address change |
| `mail.address.delete` | Address change |
