import argparse
import os
import uuid

from smoke import item, operation, request


def run(url, username, secret):
    def login():
        return request(url, '/api/login', data={'username': username, 'password': secret})['token']

    writer, reader = login(), login()
    device = str(uuid.uuid4())

    def write(token, route, change, expected=200):
        result = request(url, route, token, {'operations': [change]}, expected, device)
        return result['results'][0] if result else None

    def pull():
        cursor = 0
        received = {}
        while True:
            page = request(url, f'/api/changes?cursor={cursor}&limit=100', reader, device=device)
            received.update((change['itemId'], change['item']) for change in page['changes'])
            if not page['hasMore']:
                return received
            cursor = page['cursor']

    modern, legacy = '/api/favorite-summaries/operations', '/api/operations'
    for original, change in (
        (item('note', title='选区', text='选中的原文'), {'text': '不同的原文'}),
        (item('bookmark', title='网页', url='https://example.com/'), {'url': 'https://example.com/new'}),
    ):
        entry = str(uuid.uuid4())
        analyzed = {**original, 'summary': '摘要', 'tags': ['主题']}
        write(writer, modern, operation(entry, 0, {**analyzed, 'summary': ' '}), 400)
        write(writer, modern, operation(entry, 0, {**analyzed, 'summary': '大' * 2049}), 400)
        create = operation(entry, 0, analyzed)
        receipt = write(writer, modern, create)
        assert receipt['status'] == 'applied'
        assert write(writer, modern, create) == receipt
        assert pull()[entry] == analyzed

        metadata = {**original, 'title': '旧客户端改标题', 'tags': ['旧客户端改标签']}
        assert write(reader, legacy, operation(entry, 1, metadata))['status'] == 'applied'
        assert pull()[entry] == {**metadata, 'summary': '摘要'}
        assert write(writer, modern, operation(entry, 1, analyzed))['status'] == 'conflict'
        replacement = {**metadata, **change}
        assert write(reader, legacy, operation(entry, 2, replacement))['status'] == 'applied'
        assert pull()[entry] == replacement
        assert write(writer, legacy, operation(entry, 3))['status'] == 'applied'


if __name__ == '__main__':
    parser = argparse.ArgumentParser()
    parser.add_argument('url')
    parser.add_argument('username')
    options = parser.parse_args()
    run(options.url.rstrip('/'), options.username, os.environ['CLIPSHELF_TEST_PASSWORD'])
    print('Favorite summary synchronization passed')
