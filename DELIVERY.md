# Delivery and migration

Backend has no automatic image publication, release or deployment workflow. Retain local Rust, static configuration and isolated gateway checks. The KMP app provides the client build artifacts.

## Web app bundle

The KMP web app serves / and every UI route, including /tv, from one bundle that
is built separately in the app repository. This repository builds only the
server binary; the runtime image sets VIPTV_TV_DIST=/app/tv and ships no UI
bundle, so the operator supplies the dist at that path. The release artifact
workflow builds and uploads the server binary only.

## Runtime and production boundary

The backend is a control plane: no embedded FFmpeg/GPU/media relay/WARP sidecar.
Independent gateway settings and private operator environment remain separately
owned. Preserve viptv_viptv_data, account/profile/history/provider/addon IDs,
keyrings and exact HTTPS origin. Keep private deployment overlays/env for review and rollback; removed public
overlays must not be reapplied as active backend configuration.

Production promotion, explicit ownership/encryption/retirement and rollback
are separately approved. Follow DEPLOYMENT.md and docs/RUNTIME_RETIREMENT.md
only after reviewing actual current state and durable private backups. Source
commits, local image builds and fixture passes do not establish a live deploy.
