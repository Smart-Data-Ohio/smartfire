import { Effect } from "effect";
import type { GifCategoryList } from "../gen/GifCategoryList.ts";
import type { GifConfig } from "../gen/GifConfig.ts";
import type { GifList } from "../gen/GifList.ts";
import type { GifSuggestions } from "../gen/GifSuggestions.ts";
import { call, get, wire } from "./call.ts";

export const gifConfig = Effect.fn("api.gifConfig")(function* () {
  return yield* call(get("/gifs/config"), wire<GifConfig>());
});

export const searchGifs = Effect.fn("api.searchGifs")(function* (query: string, page = 1) {
  return yield* call(get("/gifs/search", { q: query, page: String(page) }), wire<GifList>());
});

export const trendingGifs = Effect.fn("api.trendingGifs")(function* (page = 1) {
  return yield* call(get("/gifs/trending", { page: String(page) }), wire<GifList>());
});

export const gifCategories = Effect.fn("api.gifCategories")(function* () {
  return yield* call(get("/gifs/categories"), wire<GifCategoryList>());
});

export const gifSuggestions = Effect.fn("api.gifSuggestions")(function* (query: string) {
  return yield* call(get("/gifs/suggestions", { q: query }), wire<GifSuggestions>());
});

export const gifAutocomplete = Effect.fn("api.gifAutocomplete")(function* (query: string) {
  return yield* call(get("/gifs/autocomplete", { q: query }), wire<GifSuggestions>());
});
