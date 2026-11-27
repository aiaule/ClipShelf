import argparse
import datetime
import os
import uuid

from image_library_smoke import image
from smoke import item, operation, request


def run(url, username, outsider, password):
    def login(user):
        return request(url, '/api/login', data={'username': user, 'password': password})['token']

    owner, receiver, other = login(username), login(username), login(outsider)
    local, remote = str(uuid.uuid4()), str(uuid.uuid4())

    def items(token, device=None, cursor=0, limit=100):
        return request(url, f'/api/changes?cursor={cursor}&limit={limit}', token, device=device)

    def write(token, device, entry_id, version, body, status=200):
        result = request(url, '/api/device-items/operations', token,
                         {'operations': [operation(entry_id, version, body)]}, status, device)
        return result['results'][0] if result else None

    before = items(owner)['cursor']
    other_items = items(other)['cursor']
    entry_id = str(uuid.uuid4())
    folder_id = str(uuid.uuid4())
    command_id = str(uuid.uuid4())
    file_id = str(uuid.uuid4())
    shared_note = item('note', title='书架', text='共享内容')
    private_note = {**shared_note, 'text': '仅本机正文', 'visibility': 'device'}
    folder = {**item('folder', title='项目', text='/Users/example/private directory'), 'visibility': 'device'}
    command = {**item('command', title='测试', text='echo harmless'), 'visibility': 'device'}
    file = {**item('file', title='本机文档', text='/Users/example/private.pdf'), 'visibility': 'device'}
    assert write(owner, local, entry_id, 0, shared_note)['status'] == 'applied'
    seen = items(receiver, remote, before)
    assert seen['changes'][0]['item'] == shared_note
    write(owner, None, folder_id, 0, folder, 400)
    write(owner, local, folder_id, 0, {**folder, 'visibility': 'shared'}, 400)
    write(owner, None, file_id, 0, file, 400)
    write(owner, local, file_id, 0, {**file, 'visibility': 'shared'}, 400)
    assert write(owner, local, entry_id, 1, private_note)['status'] == 'applied'
    assert write(owner, local, folder_id, 0, folder)['status'] == 'applied'
    assert write(owner, local, command_id, 0, command)['status'] == 'applied'
    assert write(owner, local, file_id, 0, file)['status'] == 'applied'
    assert write(receiver, remote, entry_id, 2, shared_note)['status'] == 'conflict'
    assert write(receiver, None, command_id, 1, None)['status'] == 'conflict'
    masked = items(receiver, remote, seen['cursor'], 2)
    assert masked['hasMore'] and masked['cursor'] > seen['cursor']
    rest = items(receiver, remote, masked['cursor'])
    assert len(masked['changes'] + rest['changes']) == 4
    assert all(change['item'] is None and change['hidden'] for change in masked['changes'] + rest['changes'])
    assert all(change['item'] is None and 'hidden' not in change for change in items(receiver, cursor=before)['changes'])
    assert {change['itemId']: change['item'] for change in items(owner, local, before)['changes']} == {
        entry_id: private_note, folder_id: folder, command_id: command, file_id: file,
    }
    assert not items(other, local, other_items)['changes']
    assert write(owner, local, entry_id, 2, shared_note)['status'] == 'applied'
    assert items(receiver, remote, rest['cursor'])['changes'][0]['item'] == shared_note
    assert write(owner, local, folder_id, 1, None)['status'] == 'applied'
    assert write(receiver, remote, folder_id, 2, folder)['status'] == 'conflict'

    icon_id = str(uuid.uuid4())
    bookmark = item('bookmark', title='手填图标', url='https://example.com/page')
    with_icon = {**bookmark, 'iconUrl': 'https://cdn.example.com/icon.svg?size=32'}
    baseline = items(receiver, remote)['cursor']

    def write_bookmark(version, body, status=200):
        return request(url, '/api/bookmark-icons/operations', owner,
                       {'operations': [operation(icon_id, version, body)]}, status, local)

    write_bookmark(0, {**with_icon, 'iconUrl': 'file:///tmp/icon.png'}, 400)
    assert write_bookmark(0, with_icon)['results'][0]['status'] == 'applied'
    received = items(receiver, remote, baseline)
    assert received['changes'][0]['item'] == with_icon
    assert write(owner, local, icon_id, 1, bookmark)['status'] == 'applied'
    assert items(receiver, remote, received['cursor'])['changes'][0]['item'] == bookmark

    def images(token, device=None, cursor=0, limit=100):
        return request(url, f'/api/image-library/changes?cursor={cursor}&limit={limit}', token, device=device)

    def image_cursor(token, device):
        cursor = 0
        while True:
            page = images(token, device, cursor)
            cursor = page['cursor']
            if not page['hasMore']:
                return cursor

    def image_op(token, device, image_id, kind, operation_id=None, **fields):
        operation_id = operation_id or str(uuid.uuid4())
        return request(url, '/api/image-library/device-operations', token,
                       {'id': image_id, 'operationId': operation_id, 'kind': kind, **fields}, device=device)

    checks = image_cursor(receiver, remote)
    other_images = image_cursor(other, local)
    png = image(1024, 1024)
    date = datetime.datetime.now(datetime.timezone.utc).isoformat()
    image_id, another = str(uuid.uuid4()), str(uuid.uuid4())
    image_op(owner, local, image_id, 'favorite', name='共享图', imagePng=png, recordedAt=date)
    visible = images(receiver, remote, checks)
    assert visible['changes'][0]['imagePng'] == png
    image_op(owner, local, image_id, 'editFavorite', name='私有图', visibility='device')
    image_op(owner, local, another, 'favorite', name='另一张共享图', imagePng=png, recordedAt=date)
    denied = str(uuid.uuid4())
    for _ in range(2):
        assert image_op(receiver, remote, image_id, 'removeFavorite', denied) == {'accepted': denied, 'hidden': True}
    image_op(receiver, None, image_id, 'renameFavorite', name='旧客户端改名')
    page = images(receiver, remote, visible['cursor'])
    assert not page['hasMore'] and len(page['changes']) == 2
    assert page['changes'][0] == {'id': image_id, 'kind': 'favorite', 'hidden': True}
    shared_image = page['changes'][1]
    assert (shared_image['id'], shared_image['name'], shared_image['imagePng']) == (another, '另一张共享图', png)
    assert images(receiver, cursor=visible['cursor'])['changes'][0] == {'id': image_id, 'kind': 'favorite'}
    private_image = images(owner, local, visible['cursor'])['changes'][0]
    assert private_image['name'] == '私有图' and private_image['visibility'] == 'device' and private_image['imagePng'] == png
    assert not images(other, local, other_images)['changes']
    image_op(owner, local, image_id, 'editFavorite', name='重新共享', visibility='shared')
    assert images(receiver, remote, page['cursor'])['changes'][0]['imagePng'] == png
    print('Favorite visibility passed: owner, second device, legacy, offline edits, paging, re-sharing and account isolation')


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description='Verify favorite visibility on two devices and two accounts')
    parser.add_argument('url')
    parser.add_argument('username')
    parser.add_argument('outsider')
    args = parser.parse_args()
    run(args.url.rstrip('/'), args.username, args.outsider, os.environ['CLIPSHELF_TEST_PASSWORD'])
