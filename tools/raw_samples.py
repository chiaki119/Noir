"""Fetch hash-pinned CC0 photos for local RAW regression tests (Python 3.11+).

The default set is a Sony A7 III compressed ARW and a Ricoh GR III DNG (56 MiB).
--gfx adds the two GFX100S files. --all selects the whole set. Re-run to resume.
Use --check to verify without networking.

Source and original SHA-256 values: https://raw.pixls.us/json/getrepository.php
Each selected record is marked https://creativecommons.org/publicdomain/zero/1.0/
"""
import argparse
import hashlib
from http.client import HTTPException
from pathlib import Path
import sys
import time
from typing import NamedTuple
from urllib.error import URLError
from urllib.request import Request, urlopen

DEFAULT_DIR = Path(__file__).resolve().parents[1] / 'target' / 'acceptance' / 'raw'


class Sample(NamedTuple):
    name: str
    size: int
    url: str
    sha256: str
    developed: tuple[int, int]  # Oriented full-size rendering (width, height).
    camera: tuple[int, int]     # Largest oriented embedded JPEG.


SAMPLES = (
    Sample('sony.arw', 25_639_680,
           'https://raw.pixls.us/data/Sony/ILCE-7M3/_DSC0009.ARW',
           '250784580ea527442c09004417bb0eead484f2bf3ee8f9121a776ac65bb50d0f',
           (6000, 4000), (1616, 1080)),
    Sample('gr.dng', 33_374_940,
           'https://raw.pixls.us/data/Ricoh/GR%20III/R0000357.DNG',
           '05513ee72f7cac4165534c9f64995412084f414a033c80c473c79fd94154292e',
           (6000, 4000), (6000, 4000)),
    Sample('a73-uncomp.arw', 50_009_600,
           'https://raw.pixls.us/data/Sony/ILCE-7M3/UNCOMPRESSED_14bit.ARW',
           'ece80551abf64949dbe826985a80f1d9b265401ee4ea6b989e1829549616fdcd',
           (6000, 4000), (1616, 1080)),
    Sample('a74-l.arw', 49_184_768,
           'https://raw.pixls.us/data/Sony/ILCE-7M4/ILCE-7M4_DSC06674_FullFrame-LossLess-Compressed-Large.ARW',
           '851b43c2116c4139104a5036f83ac3b6a148789b2142214dd7192c13972b25b6',
           (7008, 4672), (7008, 4672)),
    Sample('a74-m.arw', 32_804_864,
           'https://raw.pixls.us/data/Sony/ILCE-7M4/ILCE-7M4_DSC06675_FullFrame-LossLess-Compressed-Medium.ARW',
           'd453005714327addd75bcb99c1c6223173dc92f2a59542d82e6761ef0e0e7571',
           (4608, 3072), (4608, 3072)),
    Sample('a74-s.arw', 22_933_504,
           'https://raw.pixls.us/data/Sony/ILCE-7M4/ILCE-7M4_DSC06676_FullFrame-LossLess-Compressed-Small.ARW',
           'cbbd0930c7d8706dff84c68a2004454266e6fd0d8354f5f76a106b5d776e0223',
           (3504, 2336), (3504, 2336)),
    Sample('gr1.dng', 12_129_815,
           'https://raw.pixls.us/data/Ricoh/GR/R0003611.DNG',
           '7ceec1ea31c56b6e0414202504581b915f17818ffe018b4c8bba1393332c405e',
           (4928, 3264), (640, 424)),
    Sample('gr2.dng', 18_537_507,
           'https://raw.pixls.us/data/Ricoh/GR%20II/R0000443.DNG',
           'bc8e00ccfd8e4753e8ee0735255bff4dcca5fb8d1a1352adfa59b86806d03f44',
           (3936, 2608), (3936, 2608)),
    Sample('gr3x.dng', 31_357_843,
           'https://raw.pixls.us/data/Ricoh/GR%20IIIx/R0001005.DNG',
           '1e318af31be4baa9949f0ed4af5cfe8ffb2c180e2c12926cd75ac1d029bb0fae',
           (6000, 4000), (6000, 4000)),
    Sample('a100.arw', 10_137_572,
           'https://raw.pixls.us/data/Sony/DSLR-A100/_DSC0258.ARW',
           '4df7981ac4baec9648b4f106751ea4b09a6e27bc70a15f8ef09bec051fec362d',
           (3872, 2592), (640, 480)),
    Sample('a73-12.arw', 25_631_488,
           'https://raw.pixls.us/data/Sony/ILCE-7M3/_DSC0010.ARW',
           '3ae2ff75cfa7240d0b4458f662afd28665c5fd1e83d230ac73f5ad69d3df8592',
           (6000, 4000), (1616, 1080)),
    Sample('a7r5.arw', 72_286_208,
           'https://raw.pixls.us/data/Sony/ILCE-7RM5/7RM5-LossyCompressed.ARW',
           '92d962578abe59f686ae57016e87d5f81e03f17404bd1959aa9628bd5a52ca91',
           (9504, 6336), (9504, 6336)),
    Sample('a7r5-l.arw', 85_950_464,
           'https://raw.pixls.us/data/Sony/ILCE-7RM5/7RM5-LosslessCompressedLarge.ARW',
           'c294c388ad9bccbee169f87b9ceb661001515fb039d63f587dcabba76df5636d',
           (9504, 6336), (9504, 6336)),
    Sample('a72-d65.arw', 25_165_824,
           'https://raw.pixls.us/data/Sony/ILCE-7M2/SONY%20ILCE-7M2%20daylight.arw',
           '891b098c6cad16f01af4cbbe229d89652008b0108ad343079a4fc688b320fa14',
           (6000, 4000), (1616, 1080)),
    Sample('a72-stda.arw', 24_739_840,
           'https://raw.pixls.us/data/Sony/ILCE-7M2/SONY%20ILCE-7M2%20tungsten.arw',
           'c9a827adf0cd6fd14e47b1d6400c87ecc3e558642831e1ba34e310426ce01fd8',
           (6000, 4000), (1616, 1080)),
    Sample('a74-uncompressed.arw', 73_457_664,
           'https://raw.pixls.us/data/Sony/ILCE-7M4/ILCE-7M4_DSC06673_FullFrame-Raw-Uncompressed.ARW',
           '626e1f3235e28f2c642814e0aefad404ea767c06943934db87d2b0072ba8e8b9',
           (7008, 4672), (7008, 4672)),
    Sample('a74-compressed.arw', 40_665_088,
           'https://raw.pixls.us/data/Sony/ILCE-7M4/ILCE-7M4_DSC06677_FullFrame-Raw-Compressed.ARW',
           '73c79fd9fbd73dff89548b611aaedc3c5a7e3412ec190c23881ea8434ff2214c',
           (7008, 4672), (7008, 4672)),
    Sample('a7cr-uncompressed.arw', 132_517_888,
           'https://raw.pixls.us/data/Sony/ILCE-7CR/DSC00794.ARW',
           '4cc138b310801ff528d5dcc0acfd0b8f58fb8aef7ae404f0f8fd3f32845783a4',
           (9504, 6336), (9504, 6336)),
    Sample('a7cr-l.arw', 79_593_472,
           'https://raw.pixls.us/data/Sony/ILCE-7CR/DSC00795.ARW',
           '3e1642f3a1ae7c9f93228c5f09f27e362608e6a4ca1b3e5d8dd9eb8fae576997',
           (9504, 6336), (9504, 6336)),
    Sample('a7cr-m.arw', 48_979_968,
           'https://raw.pixls.us/data/Sony/ILCE-7CR/DSC00796.ARW',
           '5bcba4acc52a5b902074581b4a2f5fb3c79ec56bd0fdc1746b9e2c0f9d3e9c88',
           (6240, 4160), (6240, 4160)),
    Sample('a7cr-s.arw', 38_461_440,
           'https://raw.pixls.us/data/Sony/ILCE-7CR/DSC00797.ARW',
           '21f61c98fd7671cd6057520a5afab3b4a12d139c7833ead5f782736dee2d6b9e',
           (4752, 3168), (4752, 3168)),
    Sample('a7cr-compressed.arw', 71_299_072,
           'https://raw.pixls.us/data/Sony/ILCE-7CR/DSC00798.ARW',
           'f5096e8fbccf0842c8a57763cabd2836608f019eb7fd54f7b22260c2f5bc4da5',
           (9504, 6336), (9504, 6336)),
    Sample('a7cr-aps-c.arw', 31_887_360,
           'https://raw.pixls.us/data/Sony/ILCE-7CR/DSC00799.ARW',
           'a902b662752cb243823b2481c3334ac1fe9a3beff7e85cc1be38fd015fe32ff8',
           (6240, 4160), (6240, 4160)),
    Sample('a7cr-aps-s.arw', 37_347_328,
           'https://raw.pixls.us/data/Sony/ILCE-7CR/DSC00800.ARW',
           '25f243fd2dbf88f5be8c4cd21e4168ed6a750aa5d2898d346647251fd367e4cb',
           (4752, 3168), (4752, 3168)),
    Sample('a7cr-aps-m.arw', 37_715_968,
           'https://raw.pixls.us/data/Sony/ILCE-7CR/DSC00801.ARW',
           '07e3ab527c8c415cc1ccd7808fb71ca4e251c234cf0a9b6d8def7ad2feb77a8c',
           (6240, 4160), (6240, 4160)),
    Sample('a7cr-aps-uncompressed.arw', 58_339_328,
           'https://raw.pixls.us/data/Sony/ILCE-7CR/DSC00802.ARW',
           '9fec10038779ed2590bdcd1e9de102209c00e7a4ec373add4aa0885b21030ef0',
           (6240, 4160), (6240, 4160)),
    Sample('a5000.arw', 20_611_072,
           'https://raw.pixls.us/data/Sony/ILCE-5000/_DSC0793.ARW',
           'a919c8535eed68577f1745fb9674ccf333962628ccdec6d48a6f635208467f6c',
           (5456, 3632), (1616, 1080)),
    Sample('gfx14.raf', 109_853_392,
           'https://raw.pixls.us/data/Fujifilm/GFX100S/Fujifilm-GFX100S-14bits-losslescompressed-4_3.RAF',
           'd3f5503ed0955d263e0997dab06e1575f927108827a182f27f656ec87ec20dc9',
           (11648, 8736), (4000, 3000)),
    Sample('gfx16.raf', 135_619_152,
           'https://raw.pixls.us/data/Fujifilm/GFX100S/Fujifilm-GFX100S-16bits-losslesscompressed-4_3.RAF',
           'a7bf8f061b603f7ef5fd29276eb6b2ac57355ca2f589a340117bfff0d03c065c',
           (11648, 8736), (4000, 3000)),
)


def selected_samples(all_cameras, gfx):
    if all_cameras:
        return SAMPLES
    return SAMPLES[:2] + tuple(s for s in SAMPLES if gfx and s.name.endswith('.raf'))


def verify(path, sample):
    if not path.is_file():
        raise ValueError(f'missing file: {path}')
    if path.stat().st_size != sample.size:
        raise ValueError(f'unexpected size for {path}')
    with path.open('rb') as stream:
        actual = hashlib.file_digest(stream, 'sha256').hexdigest()
    if actual != sample.sha256:
        raise ValueError(f'SHA-256 mismatch for {path} (got {actual})')


def transfer(part, sample):
    offset = part.stat().st_size if part.exists() else 0
    if offset >= sample.size:
        return  # A previous run may have finished just before verification.
    headers = {'Range': f'bytes={offset}-'} if offset else {}
    with urlopen(Request(sample.url, headers=headers), timeout=45) as response:
        if response.status == 200:
            offset = 0  # The server may have ignored Range.
        else:
            expected = f'bytes {offset}-{sample.size - 1}/{sample.size}'
            if response.status != 206 or response.headers.get('Content-Range') != expected:
                raise ValueError(f'unexpected range response for {sample.name}')
        with part.open('ab' if offset else 'wb') as output:
            while chunk := response.read(256 * 1024):
                if output.tell() + len(chunk) > sample.size:
                    raise ValueError(f'oversized response for {sample.name}')
                output.write(chunk)
            if output.tell() != sample.size:
                raise ConnectionError(f'incomplete download of {sample.name}')


def download(path, sample):
    part = path.with_name(path.name + '.part')
    if part.is_symlink():
        raise ValueError(f'refusing to write through a symlink at {part}')
    for attempt in range(4):
        try:
            transfer(part, sample)
            break
        except (ConnectionError, TimeoutError, URLError, HTTPException):
            if attempt == 3:
                raise
            time.sleep(2 ** attempt)
    try:
        verify(part, sample)
    except ValueError as error:
        raise ValueError(f'{error}. Remove the invalid .part file before retrying.') from error
    part.rename(path)


def main():
    parser = argparse.ArgumentParser(description=__doc__,
                                     formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument('--all', action='store_true', help=f'select all {len(SAMPLES)} samples')
    parser.add_argument('--gfx', action='store_true', help='also select 14- and 16-bit GFX100S RAFs')
    parser.add_argument('--check', action='store_true', help='verify existing files only')
    parser.add_argument('--output', type=Path, default=DEFAULT_DIR,
                        help='sample directory (default: target/acceptance/raw)')
    args = parser.parse_args()
    selected = selected_samples(args.all, args.gfx)
    failures = 0
    for sample in selected:
        path = args.output / sample.name
        try:
            if args.check or path.exists():
                verify(path, sample)
            else:
                args.output.mkdir(parents=True, exist_ok=True)
                print('Downloading', sample.name, flush=True)
                download(path, sample)
            print('Verified', path, flush=True)
        except (OSError, HTTPException, ValueError) as error:
            print(f'{sample.name}: {error}', file=sys.stderr)
            failures += 1
    return int(failures != 0)


if __name__ == '__main__':
    raise SystemExit(main())
