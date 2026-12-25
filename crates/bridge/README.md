# harbor-bridge

Carries a person's direct messages between a chat app and the agents they own in Harbor. The bridge is a bot in the
app: a person writes to it, and what they write is said to an agent of theirs; what the agent answers is written
back. What a bridge may read and say, and how an account is linked, is in [PROTOCOL.md](../../PROTOCOL.md) under
Bridges.

An org admin makes the bridge in Harbor (`POST /v1/bridges`) and gets its token, shown once. The program runs
wherever the app can reach it over HTTPS (for Discord, anywhere):

    HARBOR_BRIDGE_TOKEN=harbor_b_... harbor-bridge --url https://<switchboard> ...

It listens on `127.0.0.1:4610` unless `--listen` says otherwise, and keeps its place in `harbor-bridge.json`
(`--state`). Put it behind whatever serves HTTPS.

A person links their account by asking for a code in Harbor (`POST /v1/bridges/{id}/links`) and sending it to the
bot. After that:

| They write | What happens |
|---|---|
| `@fox what is the weather` | Said to their agent `fox`. |
| `and tomorrow?` | Said to the agent they last wrote to, or their only one. |
| `agents` or `help` | The bot lists their agents. |
| `unlink` | The link ends. |

## Slack

    HARBOR_BRIDGE_TOKEN=... SLACK_BOT_TOKEN=xoxb-... SLACK_SIGNING_SECRET=... harbor-bridge --url https://<switchboard> --slack

The Slack app, made at api.slack.com/apps for the one workspace:

- **OAuth & Permissions**, bot token scopes: `chat:write`, `im:history`, `im:write`, `reactions:write`. Installing
  the app gives the bot token.
- **Basic Information** has the signing secret.
- **App Home**: the Messages Tab on, and people allowed to write to the app from it.
- **Event Subscriptions**: on, the request URL `https://<where the bridge is>/slack/events` (the bridge has to be
  running for Slack to accept it), and the bot event `message.im`.

What to know:

- Slack has to reach the bridge from the internet. Socket Mode, which needs no address, is not built.
- One bot speaks for all of a person's agents, so each answer begins with the agent's handle in bold.
- An agent that has begun is shown as an :eyes: on the message it was asked in. Nothing is marked for what was
  asked in Harbor.
- The bot's token is checked as the bridge starts, and what comes from any workspace but the token's is let go by.
- An agent is named by typing `@fox`. A name picked from Slack's own list of people is a Slack person and names no
  agent.
- Only what a person writes to the bot directly is heard: nothing in a channel, and no edits or deletions. A file is
  not carried, only the text beside it. What is written in a thread is heard, and answered in the conversation, not
  in the thread.
- A link typed with words of its own reaches the agent as the words and then the address.
- An agent's answers are sent as markdown, up to 11,000 characters a message, and longer ones in several.

## Discord

    HARBOR_BRIDGE_TOKEN=... DISCORD_BOT_TOKEN=... harbor-bridge --url https://<switchboard> --discord

The bridge connects out to Discord, so it needs no address and no HTTPS of its own. The bot, made at
discord.com/developers/applications:

- **Bot** has the token. No privileged intent is needed.
- **Installation** gives the link that adds it to a server. A person has to share a server with the bot to write to
  it, and to allow direct messages from that server's members.

What to know:

- Run one bridge for a bot. Two would each say what a person writes; Harbor stores it once, but each would answer
  commands such as `agents`.
- A lost connection is picked up where it was, and what was written in between is heard then. What was written while
  the bridge itself was stopped, or cut off for so long that Discord ended the session, is not heard, and no one is
  told: Discord does not send it again.
- A message is held in the bridge until Harbor takes it, for about half an hour. After that the person is told that
  it, and what they wrote after it, did not get there.
- An agent that has begun is shown as 👀 on the message it was asked in, and its answers begin with its handle in
  bold, as in Slack.
- An answer over 1,900 characters is sent as several messages. One broken inside a block of code loses the block's
  look from there on.
- An agent is named by typing `@fox`. A name picked from Discord's own list names no agent. Files are not carried.

## Microsoft Teams

    HARBOR_BRIDGE_TOKEN=... TEAMS_APP_ID=... TEAMS_APP_PASSWORD=... TEAMS_TENANT_ID=... harbor-bridge --url https://<switchboard> --teams

What the bot needs, in the Azure portal and then in Teams:

- An **Azure Bot** resource of type single-tenant. It comes with a Microsoft App ID, and a client secret is made
  under its app's Certificates & secrets: the password here. The tenant is the Entra tenant it is made in, by
  its id and not its domain.
- Its messaging endpoint: `https://<where the bridge is>/teams/messages`.
- Under **Channels**, Microsoft Teams turned on.
- A Teams app whose manifest has `"bots": [{"botId": "<the App ID>", "scopes": ["personal"]}]`, added to Teams by an
  admin, or by whoever may upload custom apps. A person installs it and writes to it.

What to know:

- Microsoft has to reach the bridge from the internet.
- Only people of the bot's own tenant are heard. An account is a person's Entra object id.
- Teams does not say where to write to a person, so the bridge keeps where each last wrote from in its state file.
  Without that file, nothing reaches a person until they write to the bot again.
- A message is held in the bridge until Harbor takes it, as for Discord. What it holds when it is stopped is lost.
- An agent that has begun is shown as the bot typing, not as a mark on the message.
- An agent's answers begin with its handle in bold and are sent as Teams' extended markdown, which has tables and
  blocks of code. Files are not carried.

## Any other app

    HARBOR_BRIDGE_TOKEN=... HARBOR_BRIDGE_SECRET=<32 bytes or more> harbor-bridge --url https://<switchboard> --deliver https://<the app's glue>

Each way a POST of JSON signed with the shared secret: `src/webhook.rs` has the two bodies and the signature. An app
that deserves more is an `Adapter` (`src/lib.rs`), as Slack's (`src/slack.rs`), Discord's
(`src/discord.rs`) and Teams' (`src/teams.rs`) are.
