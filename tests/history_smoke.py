import argparse
import base64
import binascii
import datetime
import os
import struct
import uuid
import zlib

from smoke import item, operation, request


def run(url, username, other_username, password):
    def login(name):
        return request(url, "/api/login", data={"username": name, "password": password})["token"]

    sender, receiver, outsider = login(username), login(username), login(other_username)
    device_a, device_b = str(uuid.uuid4()), str(uuid.uuid4())
    captured = datetime.datetime.now(datetime.timezone.utc)

    def clip(text, device):
        return {"id": str(uuid.uuid4()), "deviceId": device, "deviceName": "验收设备", "text": text, "recordedAt": captured.isoformat()}

    def history(token, path, data=None, expected=200):
        return request(url, "/api/history/" + path, token, data, expected)

    def changes(token, cursor=0, limit=100, images=False):
        return history(token, f"changes?cursor={cursor}&limit={limit}" + ("&images=true" if images else ""))

    first = clip("开始清空前", device_a)
    second = clip("清空期间新复制的内容", device_b)
    third = clip("清空提交后", device_a)
    assert changes(sender) == {"changes": [], "cursor": 0, "hasMore": False}
    history(None, "changes?cursor=0&limit=100", expected=401)
    history(sender, "upload", {"records": [{**first, "text": "invalid\u0000text"}]}, expected=400)
    assert history(sender, "upload", {"records": [first]}) == {"accepted": [first["id"]]}
    assert history(sender, "upload", {"records": [first]}) == {"accepted": [first["id"]]}
    page = changes(receiver)
    assert page["cursor"] == 1 and len(page["changes"]) == 1
    record = page["changes"][0]["record"]
    assert {key: record[key] for key in ("id", "deviceId", "deviceName", "text")} == {key: first[key] for key in ("id", "deviceId", "deviceName", "text")}
    expiry = datetime.datetime.fromisoformat(record["expiresAt"].replace("Z", "+00:00"))
    assert abs((expiry - captured).total_seconds() - 86400) < 30
    assert not changes(outsider)["changes"]

    captured_scope = history(receiver, "clear-scope", {})
    assert captured_scope == {"through": 1}
    assert history(receiver, "upload", {"records": [second]}) == {"accepted": [second["id"]]}
    manual = operation(str(uuid.uuid4()), 0, item("inbox", text="手动收件箱不受影响"))
    assert request(url, "/api/operations", sender, {"operations": [manual]})["results"][0]["status"] == "applied"
    clear = {"operationId": str(uuid.uuid4()), **captured_scope}
    history(outsider, "clear", clear, expected=400)
    assert history(receiver, "clear", clear) == {"cleared": True}
    assert history(sender, "upload", {"records": [third]}) == {"accepted": [third["id"]]}
    assert history(receiver, "clear", clear) == {"cleared": True}
    assert history(sender, "upload", {"records": [first]}) == {"accepted": [first["id"]]}
    initial = changes(sender, 0, 1)
    assert initial == {"changes": [{"id": first["id"], "record": None, "reason": "cleared"}], "cursor": 1, "hasMore": True}
    tail = changes(sender, initial["cursor"])
    assert tail["cursor"] == 4 and not tail["hasMore"]
    assert [row["id"] for row in tail["changes"] if row["record"]] == [second["id"], third["id"]]
    assert request(url, "/api/changes?cursor=0&limit=100", sender)["changes"][0]["item"] == manual["item"]
    print("history upload, 24h deadline, device origin, account isolation, clear cutoff, retries and old inbox passed")

    def chunk(kind, payload):
        body = kind + payload
        return struct.pack(">I", len(payload)) + body + struct.pack(">I", binascii.crc32(body))

    def image(height, explicit=False):
        header = struct.pack(">IIBBBBB", 1024, height, 8, 6, 0, 0, 0)
        pixels = (b"\0" * 4097) * height
        png = b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", header) + chunk(b"IDAT", zlib.compress(pixels, level=0)) + chunk(b"IEND", b"")
        return {**clip("", device_a), "imagePng": base64.b64encode(png).decode(), "manual": explicit}

    image_start = tail["cursor"]
    automatic = image(1024)
    explicit = image(1024, explicit=True)
    history(sender, "upload", {"records": [{**automatic, "imagePng": base64.b64encode(b"not a png").decode()}]}, expected=400)
    history(sender, "upload", {"records": [image(1280)]}, expected=400)
    assert history(sender, "upload", {"records": [automatic]}) == {"accepted": [automatic["id"]]}
    assert history(sender, "upload", {"records": [automatic]}) == {"accepted": [automatic["id"]]}
    assert history(sender, "upload", {"records": [explicit]}) == {"accepted": [explicit["id"]]}
    first_image = changes(receiver, image_start, images=True)
    assert first_image["hasMore"] and first_image["cursor"] == image_start + 1
    assert first_image["changes"][0]["record"]["imagePng"] == automatic["imagePng"]
    second_image = changes(receiver, first_image["cursor"], images=True)
    assert not second_image["hasMore"] and second_image["changes"][0]["record"]["manual"] is True
    assert [event["record"] for event in changes(receiver, image_start)["changes"]] == [None, None]
    assert not changes(outsider, images=True)["changes"]
    scope = history(receiver, "clear-scope", {})
    assert history(receiver, "clear", {"operationId": str(uuid.uuid4()), **scope}) == {"cleared": True}
    remaining = changes(receiver, image_start, images=True)
    assert {event["id"] for event in remaining["changes"] if event["record"]} == {explicit["id"]}
    assert any(event["id"] == automatic["id"] and event["reason"] == "cleared" for event in remaining["changes"])
    print("4 MiB PNG transfer, old client tolerance, over 5 MiB rejection, clear and manual preservation passed")
    print(second["id"])


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description="Use two fresh ClipShelf test accounts")
    parser.add_argument("url")
    parser.add_argument("username")
    parser.add_argument("other_username")
    args = parser.parse_args()
    run(args.url.rstrip("/"), args.username, args.other_username, os.environ["CLIPSHELF_TEST_PASSWORD"])
