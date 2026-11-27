import argparse
import concurrent.futures
import datetime
import json
import os
import urllib.error
import urllib.request
import uuid


def request(base, path, token=None, data=None, expected=200, device=None):
    headers = {"Authorization": f"Bearer {token}"} if token else {}
    if device is not None:
        headers["X-ClipShelf-Device"] = device
    if data is not None:
        headers["Content-Type"] = "application/json"
    req = urllib.request.Request(base + path, json.dumps(data).encode() if data is not None else None, headers)
    try:
        result = urllib.request.urlopen(req, timeout=15)
    except urllib.error.HTTPError as error:
        result = error
    with result:
        body = result.read()
        assert result.status == expected, (path, result.status, expected)
        return json.loads(body) if body and expected == 200 else None


def operation(item_id, version, item=None):
    return {"operationId": str(uuid.uuid4()), "itemId": item_id, "baseVersion": version, "item": item}


def item(kind, title="", text="", url="", tags=()):
    return {"kind": kind, "title": title, "text": text, "url": url, "tags": list(tags)}


def run(url, username, second_username, password):
    assert request(url, "/health") == {"status": "ok"}
    request(url, "/api/changes?cursor=0&limit=100", expected=401)
    request(url, "/api/login", data={"username": username, "password": str(uuid.uuid4())}, expected=401)

    def login(name):
        return request(url, "/api/login", data={"username": name, "password": password})

    first = login(username)
    second = login(username)
    other = login(second_username)
    assert first["accountId"] == second["accountId"] != other["accountId"]
    assert first["token"] != second["token"]
    sender, receiver, outsider = (account["token"] for account in (first, second, other))

    def apply(token, *ops):
        return request(url, "/api/operations", token, {"operations": ops})["results"]

    def pull(token, cursor=0, limit=100):
        return request(url, f"/api/changes?cursor={cursor}&limit={limit}", token)

    assert pull(receiver) == {"changes": [], "cursor": 0, "hasMore": False}
    assert not pull(outsider)["changes"]
    clip_id, bookmark_id = str(uuid.uuid4()), str(uuid.uuid4())
    clip = item("inbox", text="双端验收\nClipShelf")
    bookmark = item("bookmark", title="Example", url="https://example.com/", tags=["测试"])
    invalid = operation(bookmark_id, 0, {**bookmark, "url": "file:///private"})
    request(url, "/api/operations", sender, {"operations": [invalid]}, expected=400)
    invalid_text = operation(clip_id, 0, {**clip, "text": "a\u0000b"})
    request(url, "/api/operations", sender, {"operations": [invalid_text]}, expected=400)
    incomplete = operation(bookmark_id, 0, bookmark)
    del incomplete["item"]
    request(url, "/api/operations", sender, {"operations": [incomplete]}, expected=400)

    upload = operation(clip_id, 0, clip)
    deadline_start = datetime.datetime.now(datetime.timezone.utc)
    receipt = apply(sender, upload)
    assert receipt == [{"operationId": upload["operationId"], "status": "applied", "version": 1}]
    assert apply(sender, upload) == receipt
    received = pull(receiver)
    assert received["cursor"] == 1 and not received["hasMore"] and len(received["changes"]) == 1
    assert received["changes"][0]["item"] == clip
    expires = datetime.datetime.fromisoformat(received["changes"][0]["expiresAt"].replace("Z", "+00:00"))
    assert abs((expires - deadline_start).total_seconds() - 86400) < 30

    created = apply(receiver, operation(bookmark_id, 0, bookmark))[0]
    assert created["version"] == 1 and created["status"] == "applied"
    edits = [operation(bookmark_id, 1, {**bookmark, "title": title}) for title in ("Mac", "Windows")]
    with concurrent.futures.ThreadPoolExecutor(2) as pool:
        pending = [pool.submit(apply, token, op) for token, op in zip((sender, receiver), edits)]
        results = [future.result()[0] for future in pending]
    assert sorted((result["status"], result["version"]) for result in results) == [("applied", 2), ("conflict", 2)]
    first_page = pull(receiver, 1, 1)
    assert first_page["changes"][0]["version"] == 2 and first_page["cursor"] == 2 and first_page["hasMore"]
    assert pull(receiver, 2, 1)["changes"][0]["version"] == 2
    assert pull(receiver, 3)["changes"] == [] and pull(outsider)["changes"] == []
    assert apply(outsider, operation(bookmark_id, 0, bookmark))[0]["version"] == 1
    assert apply(sender, operation(bookmark_id, 2))[0]["version"] == 3
    assert pull(receiver, 3)["changes"] == [{"itemId": bookmark_id, "version": 3, "item": None, "expiresAt": None}]
    assert pull(outsider)["changes"][0]["item"] == bookmark
    assert apply(sender, operation(bookmark_id, 3, bookmark))[0]["status"] == "applied"
    print("health, login, account isolation, replay, cross-session sync, 24h expiry, pagination, concurrency and deletion passed")
    print(json.dumps({"accountId": first["accountId"], "clipId": clip_id, "bookmarkId": bookmark_id, "expectedCursor": 5}))


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description="Run with two empty smoke-test accounts")
    parser.add_argument("url")
    parser.add_argument("username")
    parser.add_argument("second_username")
    args = parser.parse_args()
    run(args.url.rstrip("/"), args.username, args.second_username, os.environ["CLIPSHELF_TEST_PASSWORD"])
