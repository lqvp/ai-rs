#!/usr/bin/env python3
"""気象庁 GIS データ + 震度観測点一覧から ai-render 埋め込み用バイナリを生成する。

入力 (事前にダウンロード):
  - 地震情報/都道府県等 GIS:  https://www.data.jma.go.jp/developer/gis/20190125_AreaInformationPrefectureEarthquake_GIS.zip
  - 地震情報/細分区域 GIS:    https://www.data.jma.go.jp/developer/gis/20240520_AreaForecastLocalE_GIS.zip
  - 震度観測点一覧表 (HTML):  https://www.data.jma.go.jp/eqev/data/kyoshin/jma-shindo.html

出力:
  - crates/ai-render/assets/jma_pref.bin     (kind=1: 都道府県ポリゴン)
  - crates/ai-render/assets/jma_area.bin     (kind=2: 細分区域ポリゴン)
  - crates/ai-render/assets/jma_stations.bin (kind=3: 震度観測点マスタ)

バイナリフォーマット (little-endian):
  u32 magic = 0x4A4D4150 ("JMAP"), u8 version=1, u8 kind, u16 reserved, u32 entry_count
  ポリゴンエントリ: u16 code_len + code(utf8) + u16 name_len + name(utf8)
                    + u32 part_count + per part: u32 point_count + point_count × (i32 lat_q, i32 lon_q)
                    lat_q/lon_q は度 × 100000 の整数
  観測点エントリ:   u16 name_len + name(utf8) + u16 region_len + region(utf8) + f32 lat + f32 lon
"""
import shapefile, struct, sys, re, html, os, math

Q = 100000  # 量子化スケール (約1m精度)

def douglas_peucker(points, tolerance):
    """Douglas-Peucker 簡略化。points: [(x,y),...]"""
    if len(points) < 3:
        return points
    keep = [False] * len(points)
    keep[0] = keep[-1] = True
    stack = [(0, len(points) - 1)]
    while stack:
        start, end = stack.pop()
        if end - start < 2:
            continue
        x1, y1 = points[start]
        x2, y2 = points[end]
        dx, dy = x2 - x1, y2 - y1
        denom = math.hypot(dx, dy)
        max_dist, max_idx = -1.0, -1
        for i in range(start + 1, end):
            x0, y0 = points[i]
            if denom == 0:
                dist = math.hypot(x0 - x1, y0 - y1)
            else:
                dist = abs(dy * x0 - dx * y0 + x2 * y1 - y2 * x1) / denom
            if dist > max_dist:
                max_dist, max_idx = dist, i
        if max_dist > tolerance:
            keep[max_idx] = True
            stack.append((start, max_idx))
            stack.append((max_idx, end))
    return [p for p, k in zip(points, keep) if k]

def write_header(f, kind, count):
    f.write(struct.pack('<IBBH I', 0x4A4D4150, 1, kind, 0, count))

def convert_polygons(shp_path, out_path, kind, tolerance):
    r = shapefile.Reader(shp_path, encoding='utf-8')
    entries = []
    total_pts_in = total_pts_out = 0
    for sr in r.iterShapeRecords():
        rec = sr.record
        code, name = str(rec[0]), str(rec[1])
        sh = sr.shape
        parts = []
        idx = list(sh.parts) + [len(sh.points)]
        for p in range(len(sh.parts)):
            pts = sh.points[idx[p]:idx[p+1]]
            total_pts_in += len(pts)
            # 経度方向は緯度依存で縮むが、簡略化の許容誤差としてはそのまま扱う
            simplified = douglas_peucker(pts, tolerance)
            if len(simplified) >= 3:
                parts.append(simplified)
                total_pts_out += len(simplified)
        entries.append((code, name, parts))
    with open(out_path, 'wb') as f:
        write_header(f, kind, len(entries))
        for code, name, parts in entries:
            cb, nb = code.encode('utf-8'), name.encode('utf-8')
            f.write(struct.pack('<H', len(cb))); f.write(cb)
            f.write(struct.pack('<H', len(nb))); f.write(nb)
            f.write(struct.pack('<I', len(parts)))
            for pts in parts:
                f.write(struct.pack('<I', len(pts)))
                for x, y in pts:
                    f.write(struct.pack('<ii', int(round(y * Q)), int(round(x * Q))))
    size = os.path.getsize(out_path)
    print(f'{out_path}: {len(entries)} entries, pts {total_pts_in} -> {total_pts_out}, {size/1024:.0f} KiB')

def convert_geojson_prefectures(geojson_path, out_path, tolerance):
    """地球地図日本由来の海岸線正確な都道府県ポリゴン (dataofjapan/land japan.geojson)
    を変換する。JMA 地震情報区域ポリゴンは海上まで矩形に延長されており
    ベース地図としては不自然なため、ベースはこちらを使い、
    JMA データは細分区域の塗り分け専用とする。
    ライセンス: 非営利は出典明記 (地図: 地球地図日本)"""
    import json
    data = json.load(open(geojson_path, encoding='utf-8'))
    entries = []
    total_pts_in = total_pts_out = 0
    for feat in data['features']:
        name = feat['properties']['nam_ja']
        code = str(feat['properties']['id'])
        geom = feat['geometry']
        polys = geom['coordinates'] if geom['type'] == 'MultiPolygon' else [geom['coordinates']]
        parts = []
        for poly in polys:
            # poly[0] が外周、poly[1:] が穴 — 全て独立リングとして保持
            for ring in poly:
                pts = [(p[0], p[1]) for p in ring]  # (lon, lat)
                total_pts_in += len(pts)
                simplified = douglas_peucker(pts, tolerance)
                if len(simplified) >= 3:
                    parts.append(simplified)
                    total_pts_out += len(simplified)
        entries.append((code, name, parts))
    with open(out_path, 'wb') as f:
        write_header(f, 1, len(entries))
        for code, name, parts in entries:
            cb, nb = code.encode('utf-8'), name.encode('utf-8')
            f.write(struct.pack('<H', len(cb))); f.write(cb)
            f.write(struct.pack('<H', len(nb))); f.write(nb)
            f.write(struct.pack('<I', len(parts)))
            for pts in parts:
                f.write(struct.pack('<I', len(pts)))
                for x, y in pts:
                    f.write(struct.pack('<ii', int(round(y * Q)), int(round(x * Q))))
    size = os.path.getsize(out_path)
    print(f'{out_path}: {len(entries)} entries, pts {total_pts_in} -> {total_pts_out}, {size/1024:.0f} KiB')


def convert_stations_json(json_path, out_path):
    """iku55/jma_int_stations の stations.json (気象庁公式資料を編集した全観測点マスタ、
    4361点) を変換する。https://github.com/iku55/jma_int_stations
    公式の一次ソースは「地震情報等に用いる震度観測点等パラメータ」(*_shindo_all.csv) で、
    本ミラーはそれを JSON 化したもの。事実データであり出典を明記して利用する。"""
    import json
    data = json.load(open(json_path, encoding='utf-8'))
    entries = []
    for st in data:
        try:
            lat = float(st['lat'])
            lon = float(st['lon'])
        except (ValueError, KeyError):
            continue
        entries.append((st['name'], st['area']['name'], lat, lon))
    with open(out_path, 'wb') as f:
        write_header(f, 3, len(entries))
        for name, region, lat, lon in entries:
            nb, rb = name.encode('utf-8'), region.encode('utf-8')
            f.write(struct.pack('<H', len(nb))); f.write(nb)
            f.write(struct.pack('<H', len(rb))); f.write(rb)
            f.write(struct.pack('<ff', lat, lon))
    size = os.path.getsize(out_path)
    print(f'{out_path}: {len(entries)} stations (full master), {size/1024:.0f} KiB')


def convert_stations(html_path, out_path):
    content = open(html_path, encoding='utf-8').read()
    rows = re.findall(r'<tr[^>]*>(.*?)</tr>', content, re.S)
    entries = []
    for row in rows:
        cells = re.findall(r'<t[dh][^>]*>(.*?)</t[dh]>', row, re.S)
        cells = [html.unescape(re.sub(r'<[^>]+>', '', c)).strip() for c in cells]
        if len(cells) < 8:
            continue
        region, name = cells[0], cells[1]
        try:
            lat = int(cells[3]) + float(cells[4]) / 60.0
            lon = int(cells[5]) + float(cells[6]) / 60.0
        except (ValueError, IndexError):
            continue
        if not name or name == '観測点名':
            continue
        entries.append((name, region, lat, lon))
    with open(out_path, 'wb') as f:
        write_header(f, 3, len(entries))
        for name, region, lat, lon in entries:
            nb, rb = name.encode('utf-8'), region.encode('utf-8')
            f.write(struct.pack('<H', len(nb))); f.write(nb)
            f.write(struct.pack('<H', len(rb))); f.write(rb)
            f.write(struct.pack('<ff', lat, lon))
    size = os.path.getsize(out_path)
    print(f'{out_path}: {len(entries)} stations, {size/1024:.0f} KiB')
    # 重複名チェック
    names = [e[0] for e in entries]
    dup = len(names) - len(set(names))
    print(f'  duplicate names: {dup}')

if __name__ == '__main__':
    base = sys.argv[1] if len(sys.argv) > 1 else '/tmp/jma-gis'
    out = sys.argv[2] if len(sys.argv) > 2 else 'crates/ai-render/assets'
    import glob
    pref_shp = glob.glob(f'{base}/pref_eq/*.shp')[0]
    area_shp = glob.glob(f'{base}/area_e/*.shp')[0]
    # 0.003deg ≈ 300m — 全国表示(縮尺約60px/deg)で0.2px以下、地域ズーム(500px/deg)でも1.5px
    convert_geojson_prefectures(f'{base}/japan.geojson', f'{out}/jma_pref.bin', 0.003)
    convert_polygons(area_shp, f'{out}/jma_area.bin', 2, 0.003)
    stations_json = f'{base}/stations.json'
    if os.path.exists(stations_json):
        convert_stations_json(stations_json, f'{out}/jma_stations.bin')
    else:
        convert_stations(f'{base}/jma-shindo.html', f'{out}/jma_stations.bin')
