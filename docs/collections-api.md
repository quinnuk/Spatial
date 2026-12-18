# Collections API

This document describes the collections endpoints on the `feature/collections-api`
branch. They are not available in the currently deployed Spatial server until
this branch is reviewed, merged and deployed.

Every endpoint requires the normal Spatial API header:

```http
Authorization: Bearer YOUR_SPATIAL_TOKEN
```

Collections are stored in the server's existing SQLite catalog database. The
server creates two protected default collections on startup:

| ID | Name |
| --- | --- |
| `favourite-atmos-tracks` | Favourite Atmos Tracks |
| `concert-sessions` | Concert Sessions |

The default collections can have their artwork and track lists changed, but
cannot be renamed or deleted. Other collections can be created, renamed and
deleted.

## List collections

```http
GET /api/collections
```

Returns collections in display order. Each collection includes an ordered
`trackIds` array. Track IDs are the same private Spatial IDs used by the
library and playback-grant endpoints.

## Create a collection

```http
POST /api/collections
Content-Type: application/json

{
  "name": "Sunday Listening",
  "artworkId": "optional-existing-artwork-id"
}
```

The `artworkId` property is optional. An empty string can be used to clear
artwork when updating a collection.

Names are trimmed, must contain 1–80 characters, and must be unique
case-insensitively.

## Update a collection

```http
PUT /api/collections/{collectionId}
Content-Type: application/json

{
  "name": "Sunday Atmos",
  "artworkId": "a1b2c3"
}
```

Both properties are optional. Default collection names are fixed.

## Delete a collection

```http
DELETE /api/collections/{collectionId}
```

Only user-created collections can be deleted. The server returns
`409 Conflict` for either default collection.

## Add a track

```http
POST /api/collections/{collectionId}/tracks
Content-Type: application/json

{
  "trackId": "spatial-track-id"
}
```

Adding a track already in the collection is idempotent: the item is not
duplicated.

## Replace or reorder the track list

```http
PUT /api/collections/{collectionId}/tracks
Content-Type: application/json

{
  "trackIds": [
    "spatial-track-id-2",
    "spatial-track-id-1"
  ]
}
```

The supplied array becomes the complete collection order. The request body limit on the server is 256 KiB. Every ID must
exist in the current Spatial library; duplicate IDs are rejected. The request
is applied transactionally, so invalid input leaves the previous list intact.
A collection can contain up to 2,000 tracks.

## Remove a track

```http
DELETE /api/collections/{collectionId}/tracks/{trackId}
```

The remaining positions are compacted automatically.

## Error responses

The endpoints use normal HTTP status codes:

- `400 Bad Request`: invalid names, artwork IDs, duplicate track IDs or excessive list size.
- `401 Unauthorized`: missing or invalid Spatial token.
- `404 Not Found`: unknown collection or track ID.
- `409 Conflict`: duplicate collection name, or attempted rename/delete of a default collection.
- `500 Internal Server Error`: unexpected database or server failure.

All collection routes sit behind the same bearer-token middleware as the
library, lyrics and artwork settings routes.
