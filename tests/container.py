"""Exercise the release image against recorded public GraphQL responses."""

import argparse
import json
import subprocess
import threading
import time
from datetime import datetime
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from urllib.error import HTTPError, URLError
from urllib.request import Request, urlopen

FIXTURES = Path(__file__).parent / "fixtures"
API = "suyori.plugin.v1.MetadataPluginService/"
BASE = "suyori.plugin.v1.PluginService/"
RECORDS = {}
for name in ("airing", "finished", "no-banner"):
    data = json.loads((FIXTURES / f"{name}.json").read_text())["data"]["Media"]
    RECORDS[data["id"]] = data


class GraphQl(BaseHTTPRequestHandler):
    def log_message(self, *_):
        pass

    def do_POST(self):
        body = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
        query = " ".join(body["query"].split())
        variables = body["variables"]
        if self.server.status != 200:
            return self.reply(
                self.server.status, {"errors": [{"message": "upstream outage"}]}
            )
        if "__typename" in query:
            return self.reply(200, {"data": {"__typename": "Query"}})
        if "type: ANIME" not in query:
            return self.reply(400, {})
        self.server.calls += 1
        if "AnimeEpisodes" in query:
            assert variables["page"] == 1 and variables["perPage"] == 50
            assert "airingSchedule(page: $page, perPage: $perPage)" in query
            assert "nodes { episode airingAt }" in query
            assert "streamingEpisodes { title thumbnail }" in query
        else:
            assert "nextAiringEpisode { episode airingAt }" in query
            assert "bannerImage" in query
        if "BatchAnimeById" in query:
            media = [RECORDS[i] for i in variables["ids"]]
            return self.reply(200, {"data": {"Page": {"media": media}}})
        return self.reply(200, {"data": {"Media": RECORDS.get(variables["id"])}})

    def reply(self, status, obj):
        data = json.dumps(obj).encode()
        self.send_response(status)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(data)))
        if status == 429:
            self.send_header("Retry-After", "35")
        self.end_headers()
        self.wfile.write(data)


def call(address, rpc, body=None):
    request = Request(
        f"http://{address}/{rpc}",
        data=json.dumps(body).encode() if body is not None else None,
        headers={"Content-Type": "application/json", "Connect-Protocol-Version": "1"},
    )
    with urlopen(request, timeout=5) as stream:
        return json.load(stream)


def external(number):
    return {"provider": "anilist", "domain": "MEDIA_DOMAIN_ANIME", "value": str(number)}


def seconds(timestamp):
    return int(datetime.fromisoformat(timestamp).timestamp())


def metadata(item, number):
    record = RECORDS[number]
    assert item["domain"] == "MEDIA_DOMAIN_ANIME"
    assert item.get("backdropUrl") == record["bannerImage"]
    next_airing = record["nextAiringEpisode"]
    if next_airing:
        assert item["nextAiringEpisode"] == next_airing["episode"]
        assert seconds(item["nextAiringAt"]) == next_airing["airingAt"]
    else:
        assert "nextAiringEpisode" not in item and "nextAiringAt" not in item


def check(address, upstream):
    assert (
        call(address, BASE + "GetManifest", {})["manifest"]["id"] == "metadata_anilist"
    )
    meta_caps = call(address, API + "GetMetadataCapabilities", {})["capabilities"]
    assert meta_caps["nativeIdProvider"] == "anilist"
    rec_caps = call(
        address,
        "suyori.plugin.v1.RecommendationPluginService/GetRecommendationCapabilities",
        {},
    )["capabilities"]
    assert rec_caps["supportedSeedIdProviders"] == ["anilist"]
    upstream.calls = 0
    for number, record in RECORDS.items():
        body = {"externalId": external(number)}
        metadata(call(address, API + "GetMediaMetadata", body)["metadata"], number)
        eps = call(address, API + "GetEpisodesMetadata", body)["episodes"]
        schedule = {
            i["episode"]: i["airingAt"] for i in record["airingSchedule"]["nodes"]
        }
        stills = {
            int(i["title"].split()[1]): i["thumbnail"]
            for i in record["streamingEpisodes"]
        }
        assert len(eps) == (record["episodes"] or len(schedule))
        for index, ep in enumerate(eps, start=1):
            assert ep["episodeRef"]["episodeNumber"] == index
            assert ep.get("stillUrl") == stills.get(index)
            if index in schedule:
                assert seconds(ep["airedAt"]) == schedule[index]
            else:
                assert "airedAt" not in ep
    batch = call(
        address,
        API + "BatchGetMediaMetadata",
        {"externalIds": [external(n) for n in RECORDS]},
    )
    assert len(batch["items"]) == len(RECORDS)
    for item in batch["items"]:
        number = next(
            int(ext["value"])
            for ext in item["externalIds"]
            if ext["provider"] == "anilist"
        )
        metadata(item, number)
    assert upstream.calls == 7
    print(
        "Verified 3 records and 53 episodes, including sparse schedule and stills, in 7 requests"
    )


def recovery(address, upstream):
    upstream.status = 429
    before = int(time.time())
    try:
        call(address, API + "GetMediaMetadata", {"externalId": external(195604)})
    except HTTPError as error:
        assert error.code == 429 and json.load(error)["code"] == "resource_exhausted"
    else:
        raise AssertionError("429 must fail")
    bucket = call(address, BASE + "GetRateLimitStatus", {})["buckets"][0]
    assert int(bucket.get("remaining", 0)) == 0
    assert before + 35 <= seconds(bucket["resetAt"]) <= int(time.time()) + 35
    assert call(address, "healthz")["state"] == "degraded"
    upstream.status = 503
    try:
        health = call(address, "healthz")
    except HTTPError as error:
        assert error.code == 503
        health = json.load(error)
    assert health["state"] == "unhealthy"
    upstream.status = 200
    assert call(address, "healthz")["state"] == "healthy"
    print("Verified Retry-After, degraded and unhealthy states, and recovery")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--engine", choices=["docker", "podman"], default="docker")
    parser.add_argument("image")
    args = parser.parse_args()

    def container(*cmd):
        return subprocess.check_output(
            [args.engine, *cmd], text=True, timeout=20
        ).strip()

    def ready(cid):
        for _ in range(70):
            for line in reversed(container("logs", cid).splitlines()):
                addr = json.loads(line).get("fields", {}).get("address", "")
                if addr.startswith("127.0.0.1:"):
                    try:
                        if call(addr, "healthz")["state"] == "healthy":
                            return addr
                    except (URLError, OSError):
                        pass
                    break
            time.sleep(0.15)
        raise AssertionError("service did not become healthy")

    with ThreadingHTTPServer(("127.0.0.1", 0), GraphQl) as upstream:
        upstream.status = 200
        threading.Thread(target=upstream.serve_forever, daemon=True).start()
        cid = container(
            "run",
            "-d",
            "--network=host",
            "--read-only",
            "--cap-drop=all",
            "--security-opt=no-new-privileges",
            "-e",
            "SUYORI_LISTEN_ADDR=127.0.0.1:0",
            "-e",
            f"ANILIST_GRAPHQL_URL=http://127.0.0.1:{upstream.server_port}/graphql",
            args.image,
        )
        try:
            addr = ready(cid)
            check(addr, upstream)
            recovery(addr, upstream)
            container("restart", "--time=3", cid)
            check(ready(cid), upstream)
            print("Verified container restart")
        finally:
            container("rm", "-f", cid)
            upstream.shutdown()


if __name__ == "__main__":
    main()
