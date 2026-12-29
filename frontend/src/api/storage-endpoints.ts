/** Agent storage: listing, previews, uploads and deletes. */
import { Effect } from "effect";
import type { StorageDeleted } from "../gen/StorageDeleted.ts";
import type { StorageFolder } from "../gen/StorageFolder.ts";
import type { StoragePreviewResponse } from "../gen/StoragePreviewResponse.ts";
import type { StorageSaved } from "../gen/StorageSaved.ts";
import { encodeStoragePath } from "../lib/storage-url.ts";
import { call, get, wire } from "./call.ts";

/** `GET /storage/:agentId?prefix=` */
export const storageFolder = Effect.fn("api.storageFolder")(function* (
  agentId: number,
  prefix: string,
) {
  return yield* call(get(`/storage/${agentId}`, { prefix }), wire<StorageFolder>());
});

/** `GET /storage_preview/:agentId/*path` */
export const storagePreview = Effect.fn("api.storagePreview")(function* (
  agentId: number,
  path: string,
) {
  return yield* call(
    get(`/storage_preview/${agentId}/${encodeStoragePath(path)}`),
    wire<StoragePreviewResponse>(),
  );
});

/** `PUT /storage/:agentId/*path` */
export const uploadStorageFile = Effect.fn("api.uploadStorageFile")(function* (
  agentId: number,
  path: string,
  file: Blob,
) {
  return yield* call(
    { method: "PUT", path: `/storage/${agentId}/${encodeStoragePath(path)}`, file },
    wire<StorageSaved>(),
  );
});

/** `DELETE /storage/:agentId/*path` */
export const deleteStoragePath = Effect.fn("api.deleteStoragePath")(function* (
  agentId: number,
  path: string,
) {
  return yield* call(
    { method: "DELETE", path: `/storage/${agentId}/${encodeStoragePath(path)}` },
    wire<StorageDeleted>(),
  );
});
