import argparse
import base64
import datetime
import os
import struct
import uuid
import zlib

from smoke import request


def image(width, height):
    def chunk(kind, payload):
        return struct.pack('>I', len(payload)) + kind + payload + struct.pack('>I', zlib.crc32(kind + payload))

    header = struct.pack('>IIBBBBB', width, height, 8, 6, 0, 0, 0)
    pixels = (b'\0' * (width * 4 + 1)) * height
    png = b'\x89PNG\r\n\x1a\n' + chunk(b'IHDR', header) + chunk(b'IDAT', zlib.compress(pixels, level=0)) + chunk(b'IEND', b'')
    return base64.b64encode(png).decode()


def run(url, username, outsider, password):
    def login(name):
        return request(url, '/api/login', data={'username': name, 'password': password})['token']

    sender, receiver, other = login(username), login(username), login(outsider)

    def changes(token, cursor=0, limit=100, status=200):
        return request(url, f'/api/image-library/changes?cursor={cursor}&limit={limit}', token, expected=status)

    def update(token, item_id, kind, operation_id=None, status=200, **fields):
        operation_id = operation_id or str(uuid.uuid4())
        result = request(url, '/api/image-library/operations', token,
                         {'id': item_id, 'kind': kind, 'operationId': operation_id, **fields}, status)
        if status == 200:
            assert result == {'accepted': operation_id}
        return operation_id

    def history(token, cursor=0):
        return request(url, f'/api/history/changes?cursor={cursor}&limit=100&images=true', token)

    start = changes(receiver)['cursor']
    history_start = history(receiver)['cursor']
    other_start = changes(other)['cursor']
    changes(None, status=401)
    changes(sender, start + 1, status=400)

    record_id = str(uuid.uuid4())
    png = image(422, 762)
    date = datetime.datetime.now(datetime.timezone.utc).isoformat()
    record = {'id': record_id, 'deviceId': str(uuid.uuid4()), 'deviceName': '测试设备',
              'text': '', 'imagePng': png, 'recordedAt': date}
    assert request(url, '/api/history/upload', sender, {'records': [record]}) == {'accepted': [record_id]}
    original = history(receiver, history_start)
    assert original['changes'][0]['record']['imagePng'] == png
    update(sender, record_id, 'renameHistory', name='测试图片原件')
    assert history(receiver, history_start) == original
    update(sender, str(uuid.uuid4()), 'renameHistory', name='不存在的历史')
    assert changes(receiver, start)['changes'] == [{'id': record_id, 'kind': 'historyName', 'name': '测试图片原件'}]
    assert not changes(other, other_start)['changes']

    update(sender, record_id, 'favorite', name='测试图片', imagePng='AAAA', recordedAt=date, status=400)
    initial = update(sender, record_id, 'favorite', name='测试图片', imagePng=png, recordedAt=date)
    update(receiver, record_id, 'renameFavorite', name='另一端改名')
    update(sender, record_id, 'favorite', initial, name='测试图片', imagePng=png, recordedAt=date)
    assert not changes(other, other_start)['changes']
    first = changes(receiver, start, 1)
    assert first['hasMore']
    second = changes(receiver, first['cursor'])
    assert not second['hasMore'] and len(second['changes']) == 1
    assert second['changes'][0]['name'] == '另一端改名' and second['changes'][0]['imagePng'] == png

    scope = request(url, '/api/history/clear-scope', sender, {})
    request(url, '/api/history/clear', sender, {'operationId': str(uuid.uuid4()), **scope})
    assert any(change['reason'] == 'cleared' and change['id'] == record_id for change in history(receiver, history_start)['changes'])
    update(sender, record_id, 'renameHistory', name='已清空，不会重建')
    assert not changes(receiver, second['cursor'])['changes']
    assert any(change['id'] == record_id and change['imagePng'] == png for change in changes(receiver, start)['changes'])

    another_id = str(uuid.uuid4())
    large = image(1024, 1024)
    update(sender, another_id, 'favorite', name='大图一', imagePng=large, recordedAt=date)
    third_id = str(uuid.uuid4())
    update(sender, third_id, 'favorite', name='大图二', imagePng=large, recordedAt=date)
    first_large = changes(receiver, second['cursor'])
    assert first_large['hasMore'] and [event['id'] for event in first_large['changes']] == [another_id]
    second_large = changes(receiver, first_large['cursor'])
    assert not second_large['hasMore'] and [event['id'] for event in second_large['changes']] == [third_id]

    update(receiver, record_id, 'removeFavorite')
    update(sender, record_id, 'renameFavorite', name='并发改名不复活收藏')
    assert changes(sender, second_large['cursor'])['changes'] == [{'id': record_id, 'kind': 'favorite'}]
    print('Image library passed: naming, account isolation, retries, pagination, clear independence and deletion')


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description='Test image library with two isolated accounts')
    parser.add_argument('url')
    parser.add_argument('username')
    parser.add_argument('outsider')
    args = parser.parse_args()
    run(args.url.rstrip('/'), args.username, args.outsider, os.environ['CLIPSHELF_TEST_PASSWORD'])
