#!/usr/bin/env python3
"""Exercise an isolated, authenticated server against the real model on loopback."""
import argparse
import base64
import http.client
import io
import json
import os
from pathlib import Path
import secrets
import subprocess
import time
import tempfile
import wave

SPEECH = '/v1/audio/speech'
MODEL = 'neutts-mini-1'
KEY = secrets.token_hex(32)


def request(port, path, status=200, auth=KEY, body=None, stream=False, routing=None):
    conn = http.client.HTTPConnection('127.0.0.1', port, timeout=150)
    headers = {'Content-Type': 'application/json'}
    if auth:
        headers['Authorization'] = 'Bearer ' + auth
    start = time.monotonic()
    conn.request('GET' if body is None else 'POST', path,
                 None if body is None else json.dumps(body).encode(), headers)
    response = conn.getresponse()
    assert response.status == status, (path, response.status, response.read(256))
    if routing:
        actual = (response.getheader('X-TTS-Languages'), response.getheader('X-TTS-Voices'))
        assert actual == routing, (actual, routing)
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
    for extra in [{'voice':'unknown'}, {'model':'unknown'}, {'input':' '}, {'speed':4.01}, {'speed':0.24}, {'response_format':'xyz'},
                  {'instructions':'not a supported preset'}, {'stream_format':'bogus'}, {'voice':{'id':'../escape'}}]:
        request(port, SPEECH, 400, body={**base, **extra})
    request(port, SPEECH, 413, body={**base, 'input':'长' * 4097})
    print('auth, metadata, validation OK')
    if {'zh','en'} <= set(health['languages']):
        languages(port)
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
        formats(port,base)
    if args.cloning:
        cloning(port,base)
    text = '清晨的阳光照进屋里，远处传来几声鸟鸣。我们沿着河边慢慢走，经过一座石桥，最后在图书馆门口停了下来。' * 5
    request(port, SPEECH, body={**base, 'input':text, 'response_format':'pcm'}, stream=True)


def languages(port):
    def pcm(text, expected, **fields):
        body={'model': MODEL, 'input': text, 'response_format':'pcm', **fields}
        return request(port, SPEECH, body=body, routing=expected)
    text='Please check your email before the meeting starts at nine.'
    en=pcm(text, ('en','amelia'), voice='amelia', language='en')
    assert pcm(text, ('en','amelia')) == en
    assert pcm(text, ('en','amelia'), voice='mei', language='auto') == en
    pcm(text, ('en','oscar'), voice='wei')
    line='请跟我读：'+text+' 谢谢。'
    mixed=pcm(line, ('zh,en','mei,amelia'), voice='alloy')
    assert mixed.startswith(pcm('请跟我读：', ('zh','mei'), voice='mei', language='zh'))
    assert en in mixed
    assert mixed.endswith(pcm('谢谢。', ('zh','mei'), voice='mei', language='zh'))
    pcm(line, ('zh,en','mei'), voice='mei', voice_mode='fixed')
    pcm(line, ('zh','mei'), voice='mei', language='zh')
    print('English, mixed PCM, fixed voice and explicit language OK')


def formats(port, base):
    magic={'mp3':b'ID3','wav':b'RIFF','opus':b'OggS','aac':b'\xff','flac':b'fLaC','pcm':b''}
    for fmt, prefix in magic.items():
        for stream in ('audio','sse'):
            payload={**base,'model':'gpt-4o-mini-tts','voice':'alloy','response_format':fmt,
                     'stream_format':stream,'speed':1.25,'instructions':'calm'}
            data=request(port,SPEECH,body=payload)
            if stream=='sse':
                events=[json.loads(x[6:]) for x in data.splitlines() if x.startswith(b'data: ')]
                assert events.pop()['type']=='speech.audio.done'
                assert events and all(x['type']=='speech.audio.delta' for x in events)
                data=b''.join(base64.b64decode(x['delta'],validate=True) for x in events)
            assert data.startswith(prefix) and len(data)>1000, (fmt,len(data))
            if fmt!='pcm':
                subprocess.run(['ffmpeg','-loglevel','error','-xerror','-i','pipe:0','-f','null','-'],input=data,check=True)
        print(fmt, 'audio & SSE decoded')
    durations=[]
    for speed in (0.25,0.8,1.,1.25,4.):
        audio=request(port,SPEECH,body={**base,'voice':{'id':'mei'},'response_format':'pcm','speed':speed})
        durations.append(len(audio)/48000)
    assert all(abs(t*s/durations[2]-1)<0.12 for s,t in zip((0.25,0.8,1,1.25,4),durations)),durations
    print('PCM 0.25x/0.8x/1x/1.25x/4x (s):', [round(t,3) for t in durations])


def cloning(port,base):
    # Use generated speech only. No personal voice recordings enter the test.
    text='欢迎参加今天的语音测试，请仔细听一下这段简单的中文介绍。'
    wav=request(port,SPEECH,body={**base,'input':text,'response_format':'wav'})
    def api(method,path,consent=None):
        conn=http.client.HTTPConnection('127.0.0.1',port,timeout=60)
        headers={'Authorization':'Bearer '+KEY}
        body=None
        if method=='POST':
            boundary=secrets.token_hex(16)
            headers['Content-Type']='multipart/form-data; boundary='+boundary
            fields={'name':'test','language':'zh','transcript':text,'consent':consent}
            body=b''.join(f'--{boundary}\r\nContent-Disposition: form-data; name="{k}"\r\n\r\n{v}\r\n'.encode() for k,v in fields.items())
            body+=f'--{boundary}\r\nContent-Disposition: form-data; name="audio_sample"; filename="test.wav"\r\nContent-Type: audio/wav\r\n\r\n'.encode()+wav+f'\r\n--{boundary}--\r\n'.encode()
        conn.request(method,path,body,headers)
        response=conn.getresponse();data=json.loads(response.read());conn.close()
        return response.status,data
    path='/v1/audio/voices'
    assert api('POST',path,'false')[0]==400
    status,voice=api('POST',path,'speaker_authorized')
    assert status==200 and 'transcript' not in voice, (status,voice)
    item=path+'/'+voice['id']
    try:
        assert api('GET',item)==(200,voice)
        data=request(port,SPEECH,body={**base,'voice':{'id':voice['id']},'response_format':'wav'})
        assert data.startswith(b'RIFF')
    finally:
        assert api('DELETE',item)[1]['deleted']
    assert api('GET',item)[0]==404
    print('synthetic sample enrollment, playback and deletion OK')


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--skip-mp3', action='store_true', help='omit all FFmpeg-dependent format and speed tests')
    parser.add_argument('--sdk', action='store_true', help='also verify the installed OpenAI Python SDK')
    parser.add_argument('--cloning',action='store_true',help='test with the optional voice encoder')
    parser.add_argument('binary', type=Path, nargs='?', default=Path('target/debug/koe-tts'))
    args = parser.parse_args()
    env = dict(os.environ, HOST='127.0.0.1', PORT='0', TTS_API_KEY=KEY, TTS_MAX_CONCURRENCY='1',
               TTS_MAX_CHARS='4096', DEFAULT_VOICE='mei', TTS_REQUEST_TIMEOUT_SECONDS='120')
    env.pop('HF_TOKEN', None)
    voice_dir=tempfile.TemporaryDirectory()
    env.update(TTS_ENABLE_CLONING=str(args.cloning).lower(),TTS_VOICE_DIR=voice_dir.name)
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
