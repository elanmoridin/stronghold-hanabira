# Self-hosting hanabira

hanabira ships as one container (`ghcr.io/elanmoridin/hanabira`) for
linux/amd64 and linux/arm64. It holds the Rust server, the static web UI and
the prebuilt reference dictionary. Your data lives in one directory.

## Quick start

```bash
curl -O https://raw.githubusercontent.com/elanmoridin/stronghold-hanabira/stronghold/compose.yaml
mkdir -p data && sudo chown 65532:65532 data   # the container runs as uid 65532 (nonroot)
docker compose up -d
# open http://localhost:8888
```

To pin a version, replace `:latest` in `compose.yaml` with a release tag
(for example `:1.2.3` or `:1.2`).

## Environment variables

All of these are optional. Put them in `.env` next to `compose.yaml`
(see `.env.example`).

| Variable | Default (in image) | Purpose |
|---|---|---|
| `HANABIRA_PASSWORD` | unset | Requires HTTP Basic auth (any username) on everything except `/api/health` |
| `HANABIRA_OPENAI_API_KEY` | unset | Enables the AI endpoints |
| `HANABIRA_OPENAI_BASE_URL` | `https://api.openai.com/v1` | Any OpenAI-compatible API |
| `HANABIRA_OPENAI_MODEL_BASIC` / `_ADVANCED` | `gpt-4o-mini` / `gpt-4o` | Model names |
| `HANABIRA_DEEPL_API_KEY` | unset | Enables DeepL translation |
| `HANABIRA_PORT` | `8080` | Listen port inside the container |
| `HANABIRA_DATABASE_URL` | `sqlite:///data/hanabira.db` | User-data database |
| `HANABIRA_AUDIO_DIR` | `/data/audio` | Root of `/audio/*` |
| `HANABIRA_JITENDEX_AUDIO_DIR` | `$HANABIRA_AUDIO_DIR/jitendex_audio` | Dir for `/d-api/v1/audio/<file>` |
| `HANABIRA_STATIC_DIR` | `/app/static` | Web UI (built into the image) |
| `HANABIRA_REFERENCE_DB` | `/app/reference.db` | Dictionary DB (built into the image, read-only) |

## The `/data` directory

```
data/
├── hanabira.db       # user data (flashcards, progress, ...); created on first start
└── audio/            # optional; served at /audio/*
    ├── grammar/ japanese/ vocab/ ...   # frontend audio (public/audio/*)
    └── jitendex_audio/                 # dictionary audio (/d-api/v1/audio/*)
```

Audio is not shipped in the image. If `audio/` is missing, audio URLs return 404
and nothing else breaks. You can also mount an existing audio tree read-only
(`- /path/to/audio:/data/audio:ro`).

## Backup and upgrade

- **Backup:** stop the container (or accept a hot copy of SQLite) and copy `./data`.
- **Upgrade:** change the tag or run `docker compose pull`, then `docker compose up -d`.
  Database migrations run automatically at startup.

## Password

Set `HANABIRA_PASSWORD` to put the whole site behind HTTP Basic auth. The
browser prompts for credentials; the username is ignored. `GET /api/health`
stays open so the healthcheck keeps working. Use HTTPS (a reverse proxy) if
the instance is reachable beyond your LAN, because Basic auth is sent in clear text.

## Healthcheck

The image has no shell or curl. Its `HEALTHCHECK` runs
`/app/hanabira-server healthcheck`, which calls `GET /api/health` on
`127.0.0.1:$HANABIRA_PORT` and exits 0 on HTTP 200, otherwise 1. Check it with
`docker inspect -f '{{.State.Health.Status}}' <container>`.
