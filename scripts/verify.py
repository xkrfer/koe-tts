#!/usr/bin/env python3
"""Exercise an isolated, authenticated server against the real model on loopback."""
import argparse
import http.client
import io
import json
import os
from pathlib import Path
import secrets
import subprocess
import time
import wave

SPEECH = '/v1/audio/speech'
MODEL = 'neutts-mini-1'
KEY = secrets.token_hex(32)


def request(port, path, status=200, auth=KEY, body=None, stream=False):
    conn = http.client.HTTPConnection('127.0.0.1', port, timeout=150)
    headers = {'Content-Type': 'application/json'}
    if auth:
        headers['Authorization'] = 'Bearer ' + auth
    start = time.monotonic()
    conn.request('GET' if body is None else 'POST', path,
                 None if body is None else json.dumps(body).encode(), headers)
    response = conn.getresponse()
    assert response.status == status, (path, response.status, response.read(256))
    if stream:
        assert response.chunked
        assert response.getheader('Content-Type') == 'audio/pcm'
        first = response.read(512)
        first_elapsed = time.monotonic() - start
        request(port, SPEECH, 429, body={'model': MODEL, 'input': '并发测试'})
        data = first + response.read()
        total = time.monotonic() - start
        duration = len(data) / 48000
        assert duration > 30 and len(data) % 2 == 0 and first_elapsed < total
        print(f'long PCM: first 512 B {first_elapsed:.3f}s, total {total:.3f}s, audio {duration:.3f}s, RTF {total/duration:.3f}')
    else:
        data = response.read()
    conn.close()
    if status >= 400:
        assert 'error' in json.loads(data)
    return data


def test(port):
    health = json.loads(request(port, '/health', auth=None))
    assert health['models_ready']
    for path in ['/v1/models', '/v1/audio/voices', SPEECH]:
        for key in (None, secrets.token_hex(32)):
            request(port, path, 401, auth=key, body={} if path == SPEECH else None)
    assert json.loads(request(port, '/v1/models'))['data'][0]['id'] == MODEL
    voices = json.loads(request(port, '/v1/audio/voices'))['data']
    print('voices:', ', '.join(v['id'] for v in voices))
    base = {'model': MODEL, 'voice': 'mei', 'input': '你好，欢迎使用语音合成服务。'}
    for extra in [{'voice':'unknown'}, {'model':'unknown'}, {'input':' '}, {'speed':2}, {'response_format':'xyz'}]:
        request(port, SPEECH, 400, body={**base, **extra})
    request(port, SPEECH, 413, body={**base, 'input':'长' * 4097})
    print('auth, metadata, validation OK')
    if args.sdk:
        from openai import OpenAI
        with OpenAI(api_key=KEY, base_url=f'http://127.0.0.1:{port}/v1', max_retries=0) as client:
            assert client.models.list().data[0].id == MODEL
            data = client.audio.speech.create(**base, response_format='wav').read()
            assert data[:4] == b'RIFF'
            with client.audio.speech.with_streaming_response.create(**base, response_format='pcm') as resp:
                assert sum(map(len, resp.iter_bytes())) > 4800
        print('OpenAI SDK OK')
    for lang, voice, text in [('zh','mei',base['input']),('en','amelia','This is a short test.'),
                              ('ja','haruka','こんにちは、今日はいい天気ですね。'),('ko','minji','안녕하세요. 반갑습니다.')]:
        if lang not in health['languages']:
            continue
        data = request(port, SPEECH, body={**base, 'input':text, 'voice':voice, 'response_format':'wav'})
        with wave.open(io.BytesIO(data)) as w:
            assert (w.getframerate(), w.getsampwidth(), w.getnchannels()) == (24000,2,1)
            assert w.getnframes() > 2400 and any(w.readframes(w.getnframes()))
            print(f'{lang} WAV: {w.getnframes()/24000:.2f}s')
    if not args.skip_mp3:
        mp3 = request(port, SPEECH, body=base)
        assert mp3.startswith(b'ID3') and len(mp3) > 1000
        print('MP3 OK')
    text = '清晨的阳光照进屋里，远处传来几声鸟鸣。我们沿着河边慢慢走，经过一座石桥，最后在图书馆门口停了下来。' * 5
    request(port, SPEECH, body={**base, 'input':text, 'response_format':'pcm'}, stream=True)


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--skip-mp3', action='store_true', help='omit the FFmpeg test on minimal systems')
    parser.add_argument('--sdk', action='store_true', help='also verify the installed OpenAI Python SDK')
    parser.add_argument('binary', type=Path, nargs='?', default=Path('target/debug/koe-tts'))
    args = parser.parse_args()
    env = dict(os.environ, HOST='127.0.0.1', PORT='0', TTS_API_KEY=KEY, TTS_MAX_CONCURRENCY='1',
               TTS_MAX_CHARS='4096', DEFAULT_VOICE='mei', TTS_REQUEST_TIMEOUT_SECONDS='120')
    env.pop('HF_TOKEN', None)
    with subprocess.Popen([args.binary.resolve(), 'serve'], env=env, stderr=subprocess.PIPE, text=True) as proc:
        try:
            for line in proc.stderr:
                print(line, end='')
                if line.startswith('koe-tts listening on '):
                    test(int(line.rsplit(':', 1)[1]))
                    break
            else:
                raise RuntimeError('server failed to start')
        finally:
            proc.terminate()
            try:
                proc.wait(timeout=10)
            except subprocess.TimeoutExpired:
                proc.kill()
            print(proc.stderr.read(), end='')
