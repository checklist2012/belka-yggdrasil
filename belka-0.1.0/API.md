# Belka HTTP and WebSocket API

This reference describes the Axum routes registered in `src/main.rs`. The Clearnet
and Yggdrasil builds share the API; deployment-specific differences (TLS, host and
network reachability) do not change the route contract.

## Conventions

- Unless noted otherwise, routes are under the server's base URL (usually `/`).
- JSON request bodies use `Content-Type: application/json`. Authenticated requests
  use the session cookie returned by `/login` or `/register`.
- Error responses use a non-2xx status and a human-readable response body. Clients
  should not depend on exact error wording.
- IDs are integers. The server may apply configured limits and permission checks.

## Accounts and profile

| Method | Path | Purpose |
|---|---|---|
| POST | `/register` | Create an account |
| POST | `/login` | Start a session |
| POST | `/join` | Join using the bootstrap/registration code |
| GET | `/me` | Current account |
| POST | `/me/presence` | Update presence |
| POST | `/me/totp` | Configure TOTP |
| POST | `/logout` | End session |
| GET | `/users` | Search/list users |
| POST | `/profile` | Update own profile |
| GET | `/users/{id}/profile` | View profile (`?server={id}` adds server role context) |
| POST, DELETE | `/users/{id}/block` | Block/unblock a user |
| GET | `/friends` | List friends |
| GET, POST | `/friends/requests` | List or send friend requests |
| POST | `/friends/requests/{id}/accept` | Accept request |
| POST | `/friends/requests/{id}/decline` | Decline request |
| DELETE | `/friends/{id}` | Remove friend |

## Servers and rooms

| Method | Path | Purpose |
|---|---|---|
| GET, POST | `/servers` | List or create servers |
| POST, DELETE | `/servers/{id}` | Update or delete a server |
| POST | `/servers/{id}/invite` | Create server invite |
| GET | `/servers/{id}/members` | List members |
| POST | `/servers/{id}/members/{user_id}` | Moderate a member |
| POST | `/servers/{id}/members/{user_id}/role` | Assign a role |
| GET, POST | `/servers/{id}/roles` | List or create roles |
| POST, DELETE | `/servers/{id}/roles/{role_id}` | Update or delete a role |
| GET, POST | `/servers/{id}/channels` | List or create channels |
| DELETE | `/servers/{id}/channels/{channel_id}` | Delete channel |
| GET | `/invites/{code}` | Preview invite |
| POST | `/invites/{code}/join` | Join via invite |
| POST | `/rooms` | Create group conversation |
| POST | `/rooms/{id}/members` | Invite a member |
| GET | `/room-invites` | List pending group invites |
| POST | `/room-invites/{id}/accept` | Accept group invite |
| POST | `/room-invites/{id}/decline` | Decline group invite |

## Conversations and messages

| Method | Path | Purpose |
|---|---|---|
| POST | `/dm` | Open/create a direct conversation |
| GET | `/conversations` | List conversations (including group participants) |
| GET | `/conversations/{id}/members` | List participants |
| GET | `/conversations/{id}/keys` | Get members' public encryption keys |
| DELETE | `/conversations/{id}` | Leave/delete conversation as permitted |
| GET, POST | `/conversations/{id}/messages` | Fetch a page or send an encrypted message |
| DELETE | `/conversations/{id}/messages/{message_id}` | Delete a message |
| GET, POST | `/conversations/{id}/messages/{message_id}/reactions` | List/toggle reactions (up to 10 per user) |
| GET, POST | `/conversations/{id}/watch` | Get/change watch state |
| GET | `/message-mute` | Current message mute status |

Message payloads are client-encrypted; this API does not expose plaintext message
content. Consult the Android and web clients for the current pagination and
encryption envelope formats.

## Voice, calls, updates and administration

| Method | Path | Purpose |
|---|---|---|
| POST | `/voice-messages` | Upload a voice message |
| GET, DELETE | `/voice-messages/{id}` | Download/delete voice message |
| POST | `/voice-messages/{id}/listened` | Mark voice message listened |
| GET | `/calls` | Call snapshot |
| GET | `/voice-media/{id}` | Upgrade to voice-media transport |
| POST | `/voice/{id}/mute/{user_id}` | Moderate voice participant |
| GET | `/rtc-config` | WebRTC configuration |
| GET | `/instances.json` | Instance directory |
| GET | `/updates/android` | Android update metadata |
| GET | `/updates/android/belka.apk` | Download Android APK |
| GET | `/patch-notes` | List patch notes |
| POST | `/patch-notes` | Create patch note (admin) |
| POST | `/patch-notes/{id}` | Update patch note (admin) |
| GET, POST | `/admin/settings` | Read/update server settings (admin) |
| POST | `/admin/cleanup-now` | Run cleanup (admin) |
| GET | `/admin/update-check` | Check available server update (admin) |
| POST | `/admin/users/{id}/badge` | Remove badge: `artist`, `sponsor` or `tester` (admin) |
| POST | `/admin/users/{id}/badge/grant` | Grant the `tester` badge (admin) |
| DELETE | `/admin/users/{id}` | Delete account (admin) |
| POST | `/admin/users/{id}/grant-admin` | Grant administrator (admin) |
| GET | `/stats`, `/public-servers` | Public stats and directory |
| POST | `/public-servers/{id}/join` | Join listed public server |
| GET | `/donation` | Read donation settings |
| POST | `/donation` | Update donation settings |
| POST | `/badge/request` | Request badge |
| GET | `/badge/requests` | List badge requests (admin) |
| POST | `/badge/requests/{id}/review` | Review badge request (admin) |

## Reactions and badges (2.42)

- `POST /conversations/{id}/messages/{message_id}/reactions` accepts `{"emoji": "..."}`
  from one of `👍 👎 ❤️ 😂 😮 😢 🙏 🔥 👏 🤔`. The toggle is per emoji: posting the
  same emoji again removes it, other emojis from the same user are untouched.
  A user may keep at most 10 distinct reactions on a single message (HTTP 409
  otherwise). `GET` returns `{emoji, count, mine}` entries.
- Badges are `+`-separated strings in `users.badge`. Users may request `artist`
  or `sponsor`; `tester` is admin-only and is granted with
  `POST /admin/users/{id}/badge/grant` and revoked with `POST /admin/users/{id}/badge`.

## Realtime

`GET /ws` upgrades the authenticated session to WebSocket. The server sends JSON
events for messages, membership changes, calls, friend requests, and other live
updates. Event payloads are implementation-defined; clients should ignore
unrecognized event types. WebRTC signaling/media uses the call and voice-media
routes alongside the configured ICE servers.

## Verify against source

The route table is defined in `src/main.rs` near `Router::new()`. Request structs,
authorization checks, response schemas and event names are defined next to each
handler. This document intentionally avoids promising stable field-level schemas
where the implementation does not declare a versioned API contract.

## Deletion and accounts (2.43)

- Public account numbers are gap-free (`account_no` in `/me` and `/users/{id}/profile`);
  the internal `id` is immutable and remains the address for APIs, crypto envelopes and JWTs.
- `DELETE /me` with `{"password":"...","totp_code":"..."}` permanently removes the
  account: messages, reactions, voice files, invites, blocks, badges, owned servers,
  active tokens (`auth_version` bump) and in-memory calls/voice seats.
- Message delete also removes reactions and voice files; conversation/channel/server
  delete also removes invites and reactions. Declined friend requests and room invites
  are hard-deleted. Orphan voice files are swept at startup.
- `DELETE /voice-messages/{id}` (sender only) recalls a voice message.
- `DELETE /patch-notes/{id}` (admin) removes a patch note.
