# AniList GraphQL samples

These are projections of three public [Media](https://anilist.gitbook.io/anilist-apiv2-docs/docs/reference/object/media) records captured on 2026-12-20. The container test serves the responses on loopback and never fetches artwork. It compares the stored airing instants directly, independent of today's date.

- `airing.json` contains a releasing series with a banner, a scheduled next episode and a known total.
- `no-banner.json` contains a releasing series with a missing banner and unknown total.
- `finished.json` has 28 episodes. The schedule begins at episode five. Only streaming entries for episodes 1, 5 and 28 are retained to test a sparse list.

To update a record, select its `Media(id: $id, type: ANIME)` node, keep the response envelope below and check the assertions against the new data. The two releasing samples originated in a page of results. Only their individual media nodes are retained.

```graphql
query EpisodeFixture($id: Int) {
  Media(id: $id, type: ANIME) {
    id
    episodes
    status
    bannerImage
    nextAiringEpisode { episode airingAt }
    airingSchedule(page: 1, perPage: 50) {
      pageInfo { currentPage hasNextPage }
      nodes { episode airingAt }
    }
    streamingEpisodes { title thumbnail }
  }
}
```
