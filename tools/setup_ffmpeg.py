"""Download a portable FFmpeg without changing PATH or installing anything globally."""
from pathlib import Path
import datetime,hashlib,json,shutil,subprocess,urllib.request,zipfile
ROOT=Path(__file__).resolve().parent/'ffmpeg'
ROOT.mkdir(parents=True,exist_ok=True)
seven=shutil.which('7z')
extension='7z' if seven else 'zip'
url=f'https://www.gyan.dev/ffmpeg/builds/ffmpeg-release-essentials.{extension}'
expected=urllib.request.urlopen(url+'.sha256',timeout=30).read().decode().split()[0].lower()
archive=ROOT/f'ffmpeg-release-essentials.{extension}'
with urllib.request.urlopen(url,timeout=30) as response,archive.open('wb') as output:
    shutil.copyfileobj(response,output,1024*1024)
actual=hashlib.sha256(archive.read_bytes()).hexdigest()
if actual!=expected: raise RuntimeError('FFmpeg download checksum mismatch')
upstream=ROOT/'upstream'
if seven: subprocess.run([seven,'x',str(archive),'-o'+str(upstream),'-y'],check=True)
else:
    with zipfile.ZipFile(archive) as zipped:
        for member in zipped.infolist():
            destination=(upstream/member.filename).resolve()
            if upstream.resolve() not in destination.parents: raise RuntimeError('Unexpected archive path')
        zipped.extractall(upstream)
shutil.copy2(next(upstream.rglob('ffmpeg.exe')),ROOT/'ffmpeg.exe')
license_path=next(iter(upstream.rglob('LICENSE*')),None)
if license_path: shutil.copy2(license_path,ROOT/'LICENSE.txt')
version=subprocess.check_output([str(ROOT/'ffmpeg.exe'),'-version'],text=True).splitlines()[0]
(ROOT/'provenance.json').write_text(json.dumps(dict(url=url,sha256=actual,version=version,downloaded_at=datetime.datetime.now(datetime.timezone.utc).isoformat(),exe_bytes=(ROOT/'ffmpeg.exe').stat().st_size),indent=2),encoding='utf-8')
print(version)
print('Portable tool:',ROOT/'ffmpeg.exe')
