//! Bounded, pure-Rust PDF text extractor for `attachment.read`.
//! Limits input size (10 MiB), decompressed stream bytes (4 MiB/stream, 16 MiB total),
//! page count (50), extracted characters (80,000), and wall-clock time (5s).
//! Fails closed on encrypted PDFs or unsupported content stream filters.
use core_domain::{CoreError, Result, domains::attachments as files};
use flate2::read::ZlibDecoder;
use std::{
    collections::{HashMap, HashSet},
    io::Read,
    time::{Duration, Instant},
};

pub(super) const MAX_PDF_BYTES: usize = 10 * 1024 * 1024;
const MAX_PAGES: usize = 50;
const MAX_CHARS: usize = 80_000;
const MAX_STREAM_DECOMPRESSED: usize = 4 * 1024 * 1024;
const MAX_TOTAL_DECOMPRESSED: usize = 16 * 1024 * 1024;
const MAX_OBJECTS: usize = 20_000;
const MAX_CMAP_ENTRIES: usize = 65_536;
const MAX_DEPTH: usize = 32;
const TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Clone, Debug)]
enum Obj {
    Null,
    Bool,
    Int(i64),
    Real(f64),
    Name(String),
    Str(Vec<u8>),
    Array(Vec<Obj>),
    Dict(HashMap<String, Obj>),
    Stream {
        dict: HashMap<String, Obj>,
        data: Vec<u8>,
    },
    Ref(u32),
}

impl Obj {
    fn as_dict(&self) -> Option<&HashMap<String, Obj>> {
        match self {
            Obj::Dict(d) | Obj::Stream { dict: d, .. } => Some(d),
            _ => None,
        }
    }
    fn as_name(&self) -> Option<&str> {
        match self {
            Obj::Name(s) => Some(s.as_str()),
            _ => None,
        }
    }
    fn as_int(&self) -> Option<i64> {
        match self {
            Obj::Int(n) => Some(*n),
            _ => None,
        }
    }
    fn as_f64(&self) -> Option<f64> {
        match self {
            Obj::Int(n) => Some(*n as f64),
            Obj::Real(f) => Some(*f),
            _ => None,
        }
    }
}

struct Budget {
    deadline: Instant,
    decompressed: usize,
}

impl Budget {
    fn new() -> Self {
        Self {
            deadline: Instant::now() + TIMEOUT,
            decompressed: 0,
        }
    }
    fn check(&self) -> Result<()> {
        if Instant::now() >= self.deadline {
            return Err(files::bad("PDF 解析超时，请下载原文件"));
        }
        Ok(())
    }
    fn flate_decode(&mut self, data: &[u8], parms: Option<&HashMap<String, Obj>>) -> Result<Vec<u8>> {
        self.check()?;
        let remaining = MAX_TOTAL_DECOMPRESSED.saturating_sub(self.decompressed);
        let cap = MAX_STREAM_DECOMPRESSED.min(remaining);
        let mut decoder = ZlibDecoder::new(data);
        let mut out = Vec::new();
        let mut buf = [0u8; 8192];
        loop {
            self.check()?;
            let n = decoder
                .read(&mut buf)
                .map_err(|_| files::bad("PDF 内容流解压失败，可下载原文件"))?;
            if n == 0 {
                break;
            }
            if out.len() + n > cap {
                return Err(files::bad("PDF 内容过大，请下载原文件"));
            }
            out.extend_from_slice(&buf[..n]);
        }
        self.decompressed += out.len();
        if let Some(p) = parms {
            let predictor = p.get("Predictor").and_then(Obj::as_int).unwrap_or(1);
            if predictor >= 10 {
                let columns = p.get("Columns").and_then(Obj::as_int).unwrap_or(1) as usize;
                let colors = p.get("Colors").and_then(Obj::as_int).unwrap_or(1) as usize;
                let bpc = p.get("BitsPerComponent").and_then(Obj::as_int).unwrap_or(8) as usize;
                return unfilter_png(&out, columns, colors, bpc);
            } else if predictor == 2 {
                return Err(unsupported());
            }
        }
        Ok(out)
    }
}

fn unsupported() -> CoreError {
    CoreError::Legacy {
        status: 503,
        message: "D14 PDF 解析 服务不可用".into(),
        code: Some("domain_unavailable"),
    }
}

fn unfilter_png(data: &[u8], columns: usize, colors: usize, bpc: usize) -> Result<Vec<u8>> {
    if columns == 0 || colors == 0 || !matches!(bpc, 1 | 2 | 4 | 8 | 16) {
        return Err(files::bad("PDF 压缩参数无效，可下载原文件"));
    }
    let bpp = (colors * bpc).div_ceil(8).max(1);
    let row_bytes = (columns * colors * bpc).div_ceil(8);
    let stride = row_bytes.checked_add(1).ok_or_else(|| files::bad("PDF 压缩参数无效"))?;
    if stride == 1 || !data.len().is_multiple_of(stride) {
        return Err(files::bad("PDF 压缩数据无效，可下载原文件"));
    }
    let mut out = Vec::with_capacity((data.len() / stride) * row_bytes);
    let mut prev = vec![0u8; row_bytes];
    for chunk in data.chunks_exact(stride) {
        let filter = chunk[0];
        let src = &chunk[1..];
        let mut row = vec![0u8; row_bytes];
        for i in 0..row_bytes {
            let left = if i >= bpp { row[i - bpp] } else { 0 };
            let up = prev[i];
            let up_left = if i >= bpp { prev[i - bpp] } else { 0 };
            let val = match filter {
                0 => src[i],
                1 => src[i].wrapping_add(left),
                2 => src[i].wrapping_add(up),
                3 => src[i].wrapping_add(((left as u16 + up as u16) / 2) as u8),
                4 => src[i].wrapping_add(paeth(left, up, up_left)),
                _ => return Err(files::bad("PDF 压缩数据无效，可下载原文件")),
            };
            row[i] = val;
        }
        out.extend_from_slice(&row);
        prev = row;
    }
    Ok(out)
}

fn paeth(a: u8, b: u8, c: u8) -> u8 {
    let p = a as i32 + b as i32 - c as i32;
    let pa = (p - a as i32).abs();
    let pb = (p - b as i32).abs();
    let pc = (p - c as i32).abs();
    if pa <= pb && pa <= pc {
        a
    } else if pb <= pc {
        b
    } else {
        c
    }
}

struct Cursor<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> Cursor<'a> {
    fn new(bytes: &'a [u8], pos: usize) -> Self {
        Self { bytes, pos }
    }
    fn eof(&self) -> bool {
        self.pos >= self.bytes.len()
    }
    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }
    fn skip_ws_and_comments(&mut self) {
        while let Some(b) = self.peek() {
            if is_ws(b) {
                self.pos += 1;
            } else if b == b'%' {
                while let Some(c) = self.peek() {
                    self.pos += 1;
                    if c == b'\n' || c == b'\r' {
                        break;
                    }
                }
            } else {
                break;
            }
        }
    }
    fn read_word(&mut self) -> &'a [u8] {
        self.skip_ws_and_comments();
        let start = self.pos;
        while let Some(b) = self.peek() {
            if is_ws(b) || is_delim(b) {
                break;
            }
            self.pos += 1;
        }
        &self.bytes[start..self.pos]
    }
    fn read_name(&mut self) -> Option<String> {
        self.skip_ws_and_comments();
        if self.peek() != Some(b'/') {
            return None;
        }
        self.pos += 1;
        let mut out = Vec::new();
        while let Some(b) = self.peek() {
            if is_ws(b) || is_delim(b) {
                break;
            }
            if b == b'#'
                && self.pos + 2 < self.bytes.len()
                && let (Some(hi), Some(lo)) = (
                    hex_val(self.bytes[self.pos + 1]),
                    hex_val(self.bytes[self.pos + 2]),
                )
            {
                out.push((hi << 4) | lo);
                self.pos += 3;
            } else {
                out.push(b);
                self.pos += 1;
            }
        }
        Some(String::from_utf8_lossy(&out).into_owned())
    }
    fn read_literal_string(&mut self) -> Option<Vec<u8>> {
        if self.peek() != Some(b'(') {
            return None;
        }
        self.pos += 1;
        let mut out = Vec::new();
        let mut depth = 1usize;
        while let Some(b) = self.peek() {
            self.pos += 1;
            match b {
                b'(' => {
                    depth += 1;
                    out.push(b'(');
                }
                b')' => {
                    depth -= 1;
                    if depth == 0 {
                        return Some(out);
                    }
                    out.push(b')');
                }
                b'\\' => {
                    let Some(esc) = self.peek() else { break };
                    self.pos += 1;
                    match esc {
                        b'n' => out.push(b'\n'),
                        b'r' => out.push(b'\r'),
                        b't' => out.push(b'\t'),
                        b'b' => out.push(0x08),
                        b'f' => out.push(0x0c),
                        b'\r' => {
                            if self.peek() == Some(b'\n') {
                                self.pos += 1;
                            }
                        }
                        b'\n' => {}
                        b'0'..=b'7' => {
                            let mut val = esc - b'0';
                            for _ in 0..2 {
                                if let Some(d @ b'0'..=b'7') = self.peek() {
                                    val = val.wrapping_mul(8).wrapping_add(d - b'0');
                                    self.pos += 1;
                                } else {
                                    break;
                                }
                            }
                            out.push(val);
                        }
                        other => out.push(other),
                    }
                }
                b'\r' => {
                    if self.peek() == Some(b'\n') {
                        self.pos += 1;
                    }
                    out.push(b'\n');
                }
                other => out.push(other),
            }
        }
        Some(out)
    }
    fn read_hex_string(&mut self) -> Option<Vec<u8>> {
        if self.peek() != Some(b'<') {
            return None;
        }
        self.pos += 1;
        let mut nibbles = Vec::new();
        while let Some(b) = self.peek() {
            self.pos += 1;
            if b == b'>' {
                break;
            }
            if let Some(v) = hex_val(b) {
                nibbles.push(v);
            }
        }
        let mut out = Vec::with_capacity(nibbles.len().div_ceil(2));
        for pair in nibbles.chunks(2) {
            let hi = pair[0];
            let lo = pair.get(1).copied().unwrap_or(0);
            out.push((hi << 4) | lo);
        }
        Some(out)
    }
    fn parse_obj(&mut self, depth: usize, budget: &Budget) -> Result<Option<Obj>> {
        budget.check()?;
        if depth > MAX_DEPTH {
            return Err(files::bad("PDF 结构嵌套过深，可下载原文件"));
        }
        self.skip_ws_and_comments();
        let Some(b) = self.peek() else {
            return Ok(None);
        };
        match b {
            b'/' => Ok(self.read_name().map(Obj::Name)),
            b'(' => Ok(self.read_literal_string().map(Obj::Str)),
            b'<' if self.bytes.get(self.pos + 1) == Some(&b'<') => {
                self.pos += 2;
                let mut dict = HashMap::new();
                loop {
                    self.skip_ws_and_comments();
                    if self.bytes.get(self.pos..self.pos + 2) == Some(b">>") {
                        self.pos += 2;
                        break;
                    }
                    let Some(key) = self.read_name() else {
                        break;
                    };
                    let Some(val) = self.parse_obj(depth + 1, budget)? else {
                        break;
                    };
                    dict.insert(key, val);
                }
                Ok(Some(Obj::Dict(dict)))
            }
            b'<' => Ok(self.read_hex_string().map(Obj::Str)),
            b'[' => {
                self.pos += 1;
                let mut arr = Vec::new();
                loop {
                    self.skip_ws_and_comments();
                    if self.peek() == Some(b']') || self.eof() {
                        if self.peek() == Some(b']') {
                            self.pos += 1;
                        }
                        break;
                    }
                    let Some(item) = self.parse_obj(depth + 1, budget)? else {
                        break;
                    };
                    arr.push(item);
                }
                Ok(Some(Obj::Array(arr)))
            }
            _ => {
                let word = self.read_word();
                if word.is_empty() {
                    self.pos += 1;
                    return Ok(None);
                }
                match word {
                    b"true" | b"false" => Ok(Some(Obj::Bool)),
                    b"null" => Ok(Some(Obj::Null)),
                    _ => {
                        let s = std::str::from_utf8(word).unwrap_or("");
                        if let Ok(n) = s.parse::<i64>() {
                            let saved = self.pos;
                            let gen_word = self.read_word();
                            let r_word = self.read_word();
                            if r_word == b"R"
                                && let Ok(num) = u32::try_from(n)
                                && std::str::from_utf8(gen_word)
                                    .ok()
                                    .and_then(|g| g.parse::<u16>().ok())
                                    .is_some()
                            {
                                return Ok(Some(Obj::Ref(num)));
                            }
                            self.pos = saved;
                            Ok(Some(Obj::Int(n)))
                        } else if let Ok(f) = s.parse::<f64>() {
                            Ok(Some(Obj::Real(f)))
                        } else {
                            Ok(Some(Obj::Name(s.to_owned())))
                        }
                    }
                }
            }
        }
    }
}

fn is_ws(b: u8) -> bool {
    matches!(b, 0 | 9 | 10 | 12 | 13 | 32)
}

fn is_delim(b: u8) -> bool {
    matches!(b, b'(' | b')' | b'<' | b'>' | b'[' | b']' | b'{' | b'}' | b'/' | b'%')
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn find_bytes(haystack: &[u8], needle: &[u8], from: usize) -> Option<usize> {
    if needle.is_empty() || from >= haystack.len() {
        return None;
    }
    haystack[from..]
        .windows(needle.len())
        .position(|w| w == needle)
        .map(|i| from + i)
}

struct Document {
    objects: HashMap<u32, Obj>,
    root: Option<u32>,
    encrypted: bool,
}

impl Document {
    fn parse(bytes: &[u8], budget: &mut Budget) -> Result<Self> {
        let header_end = bytes.len().min(1024);
        if find_bytes(&bytes[..header_end], b"%PDF-", 0).is_none() {
            return Err(files::bad("无效的 PDF 文件，可下载原文件"));
        }
        let mut objects: HashMap<u32, Obj> = HashMap::new();
        let mut root: Option<u32> = None;
        let mut encrypted = false;
        let mut cur = Cursor::new(bytes, 0);

        while !cur.eof() {
            budget.check()?;
            cur.skip_ws_and_comments();
            if cur.eof() {
                break;
            }
            if cur.bytes[cur.pos..].starts_with(b"trailer")
                && cur
                    .bytes
                    .get(cur.pos + 7)
                    .is_none_or(|b| is_ws(*b) || is_delim(*b))
            {
                cur.pos += 7;
                if let Some(Obj::Dict(d)) = cur.parse_obj(0, budget)? {
                    if d.contains_key("Encrypt") && !matches!(d.get("Encrypt"), Some(Obj::Null)) {
                        encrypted = true;
                    }
                    if let Some(Obj::Ref(r)) = d.get("Root") {
                        root = Some(*r);
                    }
                }
                continue;
            }
            let saved = cur.pos;
            let w1 = cur.read_word();
            if let Ok(num) = std::str::from_utf8(w1).unwrap_or("").parse::<u32>() {
                let w2 = cur.read_word();
                let w3 = cur.read_word();
                if w3 == b"obj"
                    && std::str::from_utf8(w2)
                        .ok()
                        .and_then(|s| s.parse::<u16>().ok())
                        .is_some()
                {
                    if objects.len() >= MAX_OBJECTS {
                        return Err(files::bad("PDF 对象数量超过限制，请下载原文件"));
                    }
                    if let Some(mut val) = cur.parse_obj(0, budget)? {
                        cur.skip_ws_and_comments();
                        if cur.bytes[cur.pos..].starts_with(b"stream")
                            && let Obj::Dict(dict) = val
                        {
                            cur.pos += 6;
                            if cur.peek() == Some(b'\r') {
                                cur.pos += 1;
                            }
                            if cur.peek() == Some(b'\n') {
                                cur.pos += 1;
                            }
                            let start = cur.pos;
                            let end = match dict.get("Length").and_then(Obj::as_int) {
                                Some(len) if len >= 0 && start + (len as usize) <= bytes.len() => {
                                    let candidate = start + len as usize;
                                    let mut probe = Cursor::new(bytes, candidate);
                                    probe.skip_ws_and_comments();
                                    if probe.bytes[probe.pos..].starts_with(b"endstream") {
                                        cur.pos = probe.pos + 9;
                                        candidate
                                    } else {
                                        let found = find_bytes(bytes, b"endstream", start)
                                            .ok_or_else(|| files::bad("PDF 数据流损坏"))?;
                                        cur.pos = found + 9;
                                        trim_stream_eol(&bytes[start..found]) + start
                                    }
                                }
                                _ => {
                                    let found = find_bytes(bytes, b"endstream", start)
                                        .ok_or_else(|| files::bad("PDF 数据流损坏"))?;
                                    cur.pos = found + 9;
                                    trim_stream_eol(&bytes[start..found]) + start
                                }
                            };
                            if dict.get("Type").and_then(Obj::as_name) == Some("XRef") {
                                if dict.contains_key("Encrypt")
                                    && !matches!(dict.get("Encrypt"), Some(Obj::Null))
                                {
                                    encrypted = true;
                                }
                                if let Some(Obj::Ref(r)) = dict.get("Root") {
                                    root = Some(*r);
                                }
                            }
                            val = Obj::Stream {
                                dict,
                                data: bytes[start..end].to_vec(),
                            };
                        }
                        if val
                            .as_dict()
                            .is_some_and(|d| d.get("Type").and_then(Obj::as_name) == Some("Catalog"))
                            && root.is_none()
                        {
                            root = Some(num);
                        }
                        objects.insert(num, val);
                        if let Some(endobj) = find_bytes(bytes, b"endobj", cur.pos) {
                            cur.pos = endobj + 6;
                        }
                        continue;
                    }
                }
            }
            cur.pos = saved;
            if let Some(nl) = bytes[cur.pos..].iter().position(|&b| b == b'\n' || b == b'\r') {
                cur.pos += nl + 1;
            } else {
                break;
            }
        }

        if encrypted {
            return Err(files::bad("暂不支持解析加密 PDF，可下载原文件"));
        }

        let mut doc = Self {
            objects,
            root,
            encrypted,
        };
        doc.expand_object_streams(budget)?;
        Ok(doc)
    }

    fn expand_object_streams(&mut self, budget: &mut Budget) -> Result<()> {
        let obj_stms: Vec<(u32, HashMap<String, Obj>, Vec<u8>)> = self
            .objects
            .iter()
            .filter_map(|(&id, obj)| match obj {
                Obj::Stream { dict, data }
                    if dict.get("Type").and_then(Obj::as_name) == Some("ObjStm") =>
                {
                    Some((id, dict.clone(), data.clone()))
                }
                _ => None,
            })
            .collect();

        for (_, dict, raw) in obj_stms {
            budget.check()?;
            let n = dict.get("N").and_then(Obj::as_int).unwrap_or(0) as usize;
            let first = dict.get("First").and_then(Obj::as_int).unwrap_or(0) as usize;
            if n == 0 || n > MAX_OBJECTS {
                continue;
            }
            let decoded = self.decode_stream_bytes(&dict, &raw, budget)?;
            if first > decoded.len() {
                continue;
            }
            let mut hdr = Cursor::new(&decoded[..first], 0);
            let mut pairs = Vec::with_capacity(n);
            for _ in 0..n {
                let obj_num = hdr.read_word();
                let off_word = hdr.read_word();
                let (Ok(num), Ok(off)) = (
                    std::str::from_utf8(obj_num).unwrap_or("").parse::<u32>(),
                    std::str::from_utf8(off_word).unwrap_or("").parse::<usize>(),
                ) else {
                    break;
                };
                pairs.push((num, off));
            }
            for (num, off) in pairs {
                if self.objects.len() >= MAX_OBJECTS {
                    break;
                }
                let start = first.saturating_add(off);
                if start >= decoded.len() {
                    continue;
                }
                let mut item_cur = Cursor::new(&decoded, start);
                if let Some(obj) = item_cur.parse_obj(0, budget)? {
                    if obj
                        .as_dict()
                        .is_some_and(|d| d.get("Type").and_then(Obj::as_name) == Some("Catalog"))
                        && self.root.is_none()
                    {
                        self.root = Some(num);
                    }
                    self.objects.entry(num).or_insert(obj);
                }
            }
        }
        Ok(())
    }

    fn resolve<'a>(&'a self, mut obj: &'a Obj) -> Option<&'a Obj> {
        for _ in 0..MAX_DEPTH {
            match obj {
                Obj::Ref(id) => obj = self.objects.get(id)?,
                other => return Some(other),
            }
        }
        None
    }

    fn decode_stream_bytes(
        &self,
        dict: &HashMap<String, Obj>,
        raw: &[u8],
        budget: &mut Budget,
    ) -> Result<Vec<u8>> {
        let filters: Vec<&str> = match dict.get("Filter").and_then(|f| self.resolve(f)) {
            None | Some(Obj::Null) => vec![],
            Some(Obj::Name(name)) => vec![name.as_str()],
            Some(Obj::Array(arr)) => arr
                .iter()
                .filter_map(|v| self.resolve(v)?.as_name())
                .collect(),
            _ => return Err(unsupported()),
        };
        if filters.is_empty() {
            return Ok(raw.to_vec());
        }
        let parms = dict
            .get("DecodeParms")
            .and_then(|p| self.resolve(p))
            .and_then(|p| match p {
                Obj::Dict(d) => Some(d),
                Obj::Array(a) => a.first().and_then(|v| self.resolve(v)?.as_dict()),
                _ => None,
            });
        let mut current = raw.to_vec();
        for (idx, filter) in filters.iter().enumerate() {
            match *filter {
                "FlateDecode" | "Fl" => {
                    let p = if idx == 0 { parms } else { None };
                    current = budget.flate_decode(&current, p)?;
                }
                _ => return Err(unsupported()),
            }
        }
        Ok(current)
    }

    fn collect_pages(
        &self,
        node_id: u32,
        inherited_resources: Option<&HashMap<String, Obj>>,
        depth: usize,
        visited: &mut HashSet<u32>,
        out: &mut Vec<(u32, Option<HashMap<String, Obj>>)>,
        budget: &Budget,
    ) -> Result<()> {
        budget.check()?;
        if depth > MAX_DEPTH || out.len() >= MAX_PAGES || !visited.insert(node_id) {
            return Ok(());
        }
        let Some(dict) = self.objects.get(&node_id).and_then(Obj::as_dict) else {
            return Ok(());
        };
        let local_res = dict
            .get("Resources")
            .and_then(|r| self.resolve(r))
            .and_then(Obj::as_dict);
        let merged = merge_resources(inherited_resources, local_res);
        match dict.get("Type").and_then(Obj::as_name) {
            Some("Page") => {
                out.push((node_id, merged));
            }
            Some("Pages") => {
                if let Some(Obj::Array(kids)) = dict.get("Kids").and_then(|k| self.resolve(k)) {
                    for kid in kids {
                        if out.len() >= MAX_PAGES {
                            break;
                        }
                        if let Obj::Ref(kid_id) = kid {
                            self.collect_pages(
                                *kid_id,
                                merged.as_ref(),
                                depth + 1,
                                visited,
                                out,
                                budget,
                            )?;
                        }
                    }
                }
            }
            _ => {}
        }
        Ok(())
    }

    fn font_maps(
        &self,
        resources: Option<&HashMap<String, Obj>>,
        budget: &mut Budget,
    ) -> Result<HashMap<String, CMap>> {
        let mut maps = HashMap::new();
        let Some(res) = resources else {
            return Ok(maps);
        };
        let Some(fonts) = res
            .get("Font")
            .and_then(|f| self.resolve(f))
            .and_then(Obj::as_dict)
        else {
            return Ok(maps);
        };
        for (name, val) in fonts {
            budget.check()?;
            let Some(font_dict) = self.resolve(val).and_then(Obj::as_dict) else {
                continue;
            };
            if let Some(Obj::Stream { dict, data }) =
                font_dict.get("ToUnicode").and_then(|u| self.resolve(u))
                && let Ok(decoded) = self.decode_stream_bytes(dict, data, budget)
            {
                maps.insert(name.clone(), CMap::parse(&decoded));
            }
        }
        Ok(maps)
    }

    fn extract(&self, budget: &mut Budget) -> Result<String> {
        let _ = self.encrypted;
        let mut pages = Vec::new();
        let mut visited = HashSet::new();
        if let Some(root_id) = self.root
            && let Some(Obj::Ref(pages_id)) = self
                .objects
                .get(&root_id)
                .and_then(Obj::as_dict)
                .and_then(|d| d.get("Pages"))
        {
            self.collect_pages(*pages_id, None, 0, &mut visited, &mut pages, budget)?;
        }
        if pages.is_empty() {
            let mut ids: Vec<u32> = self
                .objects
                .iter()
                .filter_map(|(&id, o)| {
                    (o.as_dict()?.get("Type")?.as_name()? == "Page").then_some(id)
                })
                .collect();
            ids.sort_unstable();
            for id in ids.into_iter().take(MAX_PAGES) {
                let res = self
                    .objects
                    .get(&id)
                    .and_then(Obj::as_dict)
                    .and_then(|d| d.get("Resources"))
                    .and_then(|r| self.resolve(r))
                    .and_then(Obj::as_dict)
                    .cloned();
                pages.push((id, res));
            }
        }

        let mut output = String::new();
        let mut char_count = 0usize;
        for (idx, (page_id, resources)) in pages.into_iter().enumerate() {
            budget.check()?;
            if char_count > MAX_CHARS {
                break;
            }
            let fonts = self.font_maps(resources.as_ref(), budget)?;
            let Some(dict) = self.objects.get(&page_id).and_then(Obj::as_dict) else {
                continue;
            };
            let content_streams: Vec<(&HashMap<String, Obj>, &[u8])> =
                match dict.get("Contents").and_then(|c| self.resolve(c)) {
                    Some(Obj::Stream { dict, data }) => vec![(dict, data.as_slice())],
                    Some(Obj::Array(arr)) => arr
                        .iter()
                        .filter_map(|v| match self.resolve(v)? {
                            Obj::Stream { dict, data } => Some((dict, data.as_slice())),
                            _ => None,
                        })
                        .collect(),
                    _ => vec![],
                };
            let mut combined = Vec::new();
            for (s_dict, raw) in content_streams {
                let decoded = self.decode_stream_bytes(s_dict, raw, budget)?;
                if !combined.is_empty() {
                    combined.push(b'\n');
                }
                combined.extend_from_slice(&decoded);
            }
            let pieces = extract_stream_text(&combined, &fonts, budget)?;
            let page_block = format!("\n[{}]\n{}", idx + 1, pieces.join(" "));
            char_count += page_block.chars().count();
            output.push_str(&page_block);
        }
        Ok(output)
    }
}

fn trim_stream_eol(slice: &[u8]) -> usize {
    let mut len = slice.len();
    if len >= 2 && slice[len - 2] == b'\r' && slice[len - 1] == b'\n' {
        len -= 2;
    } else if len >= 1 && (slice[len - 1] == b'\n' || slice[len - 1] == b'\r') {
        len -= 1;
    }
    len
}

fn merge_resources(
    parent: Option<&HashMap<String, Obj>>,
    child: Option<&HashMap<String, Obj>>,
) -> Option<HashMap<String, Obj>> {
    match (parent, child) {
        (None, None) => None,
        (Some(p), None) => Some(p.clone()),
        (None, Some(c)) => Some(c.clone()),
        (Some(p), Some(c)) => {
            let mut out = p.clone();
            for (k, v) in c {
                out.insert(k.clone(), v.clone());
            }
            Some(out)
        }
    }
}

#[derive(Default)]
struct CMap {
    single: HashMap<u8, String>,
    double: HashMap<u16, String>,
}

impl CMap {
    fn parse(bytes: &[u8]) -> Self {
        let mut map = CMap::default();
        let mut count = 0usize;
        let text = String::from_utf8_lossy(bytes);
        let tokens: Vec<&str> = text.split_whitespace().collect();
        let mut i = 0;
        while i < tokens.len() && count < MAX_CMAP_ENTRIES {
            match tokens[i] {
                "beginbfchar" => {
                    i += 1;
                    while i + 1 < tokens.len()
                        && tokens[i] != "endbfchar"
                        && count < MAX_CMAP_ENTRIES
                    {
                        if let (Some(src), Some(dst)) =
                            (parse_hex_token(tokens[i]), parse_hex_token(tokens[i + 1]))
                        {
                            map.insert(&src, decode_utf16be(&dst));
                            count += 1;
                        }
                        i += 2;
                    }
                }
                "beginbfrange" => {
                    i += 1;
                    while i + 2 < tokens.len()
                        && tokens[i] != "endbfrange"
                        && count < MAX_CMAP_ENTRIES
                    {
                        let lo = parse_hex_token(tokens[i]);
                        let hi = parse_hex_token(tokens[i + 1]);
                        if tokens[i + 2].starts_with('[') {
                            let mut j = i + 2;
                            let mut arr_tokens = Vec::new();
                            while j < tokens.len() {
                                let tok = tokens[j].trim_start_matches('[');
                                let end = tok.ends_with(']');
                                let clean = tok.trim_end_matches(']');
                                if !clean.is_empty() {
                                    arr_tokens.push(clean);
                                }
                                j += 1;
                                if end {
                                    break;
                                }
                            }
                            if let (Some(lo_b), Some(hi_b)) = (lo, hi)
                                && lo_b.len() == hi_b.len()
                                && (lo_b.len() == 1 || lo_b.len() == 2)
                            {
                                let start = bytes_to_u32(&lo_b);
                                let end = bytes_to_u32(&hi_b);
                                for (offset, tok) in arr_tokens.iter().enumerate() {
                                    let code = start + offset as u32;
                                    if code > end || count >= MAX_CMAP_ENTRIES {
                                        break;
                                    }
                                    if let Some(dst) = parse_hex_token(tok) {
                                        map.insert_code(lo_b.len(), code, decode_utf16be(&dst));
                                        count += 1;
                                    }
                                }
                            }
                            i = j;
                            continue;
                        } else if let (Some(lo_b), Some(hi_b), Some(mut dst_b)) =
                            (lo, hi, parse_hex_token(tokens[i + 2]))
                            && lo_b.len() == hi_b.len()
                            && (lo_b.len() == 1 || lo_b.len() == 2)
                        {
                            let start = bytes_to_u32(&lo_b);
                            let end = bytes_to_u32(&hi_b).min(start.saturating_add(4096));
                            for code in start..=end {
                                if count >= MAX_CMAP_ENTRIES {
                                    break;
                                }
                                map.insert_code(lo_b.len(), code, decode_utf16be(&dst_b));
                                count += 1;
                                increment_be(&mut dst_b);
                            }
                        }
                        i += 3;
                    }
                }
                _ => i += 1,
            }
        }
        map
    }

    fn insert(&mut self, src: &[u8], dst: String) {
        match src.len() {
            1 => {
                self.single.insert(src[0], dst);
            }
            2 => {
                self.double.insert(u16::from_be_bytes([src[0], src[1]]), dst);
            }
            _ => {}
        }
    }

    fn insert_code(&mut self, width: usize, code: u32, dst: String) {
        if width == 1 && code <= 0xff {
            self.single.insert(code as u8, dst);
        } else if width == 2 && code <= 0xffff {
            self.double.insert(code as u16, dst);
        }
    }

    fn decode(&self, raw: &[u8]) -> String {
        if !self.double.is_empty() && raw.len().is_multiple_of(2) {
            let mut out = String::new();
            let mut matched = false;
            for pair in raw.chunks_exact(2) {
                let k = u16::from_be_bytes([pair[0], pair[1]]);
                if let Some(s) = self.double.get(&k) {
                    out.push_str(s);
                    matched = true;
                } else if let Some(s) = self.single.get(&pair[0]) {
                    out.push_str(s);
                    if let Some(s2) = self.single.get(&pair[1]) {
                        out.push_str(s2);
                    }
                    matched = true;
                } else if let Some(ch) = char::from_u32(k as u32)
                    && !ch.is_control()
                {
                    out.push(ch);
                }
            }
            if matched {
                return out;
            }
        }
        if !self.single.is_empty() {
            let mut out = String::new();
            for &b in raw {
                if let Some(s) = self.single.get(&b) {
                    out.push_str(s);
                } else if (0x20..0x7f).contains(&b) {
                    out.push(b as char);
                }
            }
            return out;
        }
        decode_pdf_string(raw)
    }
}

fn parse_hex_token(tok: &str) -> Option<Vec<u8>> {
    let inner = tok.strip_prefix('<')?.strip_suffix('>')?;
    let mut nibbles = Vec::with_capacity(inner.len());
    for b in inner.bytes() {
        nibbles.push(hex_val(b)?);
    }
    let mut out = Vec::with_capacity(nibbles.len().div_ceil(2));
    for pair in nibbles.chunks(2) {
        out.push((pair[0] << 4) | pair.get(1).copied().unwrap_or(0));
    }
    Some(out)
}

fn bytes_to_u32(b: &[u8]) -> u32 {
    b.iter().fold(0u32, |acc, &v| (acc << 8) | v as u32)
}

fn increment_be(bytes: &mut [u8]) {
    for b in bytes.iter_mut().rev() {
        let (next, overflow) = b.overflowing_add(1);
        *b = next;
        if !overflow {
            break;
        }
    }
}

fn decode_utf16be(bytes: &[u8]) -> String {
    if bytes.len() == 1 {
        return (bytes[0] as char).to_string();
    }
    let units: Vec<u16> = bytes
        .chunks_exact(2)
        .map(|c| u16::from_be_bytes([c[0], c[1]]))
        .collect();
    String::from_utf16_lossy(&units)
}

fn decode_pdf_string(raw: &[u8]) -> String {
    if raw.starts_with(&[0xfe, 0xff]) {
        return decode_utf16be(&raw[2..]);
    }
    if let Ok(s) = std::str::from_utf8(raw) {
        return s.to_owned();
    }
    raw.iter().map(|&b| b as char).collect()
}

fn decode_bytes(raw: &[u8], font: Option<&str>, fonts: &HashMap<String, CMap>) -> String {
    if let Some(name) = font
        && let Some(cmap) = fonts.get(name)
    {
        return cmap.decode(raw);
    }
    decode_pdf_string(raw)
}

fn extract_stream_text(
    stream: &[u8],
    fonts: &HashMap<String, CMap>,
    budget: &Budget,
) -> Result<Vec<String>> {
    let mut cur = Cursor::new(stream, 0);
    let mut operands: Vec<Obj> = Vec::new();
    let mut in_text = false;
    let mut current_font: Option<String> = None;
    let mut pieces: Vec<String> = Vec::new();

    while !cur.eof() {
        budget.check()?;
        cur.skip_ws_and_comments();
        if cur.eof() {
            break;
        }
        let b = cur.bytes[cur.pos];
        if matches!(b, b'/' | b'(' | b'<' | b'[') {
            if let Some(obj) = cur.parse_obj(0, budget)? {
                operands.push(obj);
            }
            continue;
        }
        let word = cur.read_word();
        if word.is_empty() {
            cur.pos += 1;
            continue;
        }
        let s = std::str::from_utf8(word).unwrap_or("");
        if let Ok(n) = s.parse::<i64>() {
            operands.push(Obj::Int(n));
            continue;
        }
        if let Ok(f) = s.parse::<f64>() {
            operands.push(Obj::Real(f));
            continue;
        }
        match s {
            "BT" => in_text = true,
            "ET" => in_text = false,
            "Tf" => {
                if operands.len() >= 2
                    && let Some(name) = operands[operands.len() - 2].as_name()
                {
                    current_font = Some(name.to_owned());
                }
            }
            "Tj" | "'" | "\"" if in_text => {
                if let Some(Obj::Str(raw)) = operands.last() {
                    let decoded = decode_bytes(raw, current_font.as_deref(), fonts);
                    if !decoded.is_empty() {
                        pieces.push(decoded);
                    }
                }
            }
            "TJ" if in_text => {
                if let Some(Obj::Array(arr)) = operands.last() {
                    let mut buf = String::new();
                    for item in arr {
                        match item {
                            Obj::Str(raw) => {
                                buf.push_str(&decode_bytes(raw, current_font.as_deref(), fonts));
                            }
                            other if other.as_f64().is_some_and(|n| n < -120.0) => {
                                buf.push(' ');
                            }
                            _ => {}
                        }
                    }
                    if !buf.is_empty() {
                        pieces.push(buf);
                    }
                }
            }
            _ => {}
        }
        operands.clear();
    }
    Ok(pieces)
}

/// Extracts bounded text from PDF bytes inside a blocking worker with a 5s timeout.
pub(super) async fn extract_text(bytes: Vec<u8>) -> Result<String> {
    if bytes.len() > MAX_PDF_BYTES {
        return Err(files::bad("PDF 文件过大，请下载原文件"));
    }
    let handle = tokio::task::spawn_blocking(move || {
        let mut budget = Budget::new();
        let doc = Document::parse(&bytes, &mut budget)?;
        doc.extract(&mut budget)
    });
    match tokio::time::timeout(TIMEOUT, handle).await {
        Ok(Ok(res)) => res,
        Ok(Err(_)) => Err(CoreError::Internal),
        Err(_) => Err(files::bad("PDF 解析超时，请下载原文件")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use flate2::{Compression, write::ZlibEncoder};
    use std::io::Write;

    fn build_pdf(objects: &[Vec<u8>]) -> Vec<u8> {
        let mut doc = b"%PDF-1.4\n".to_vec();
        let mut offsets = vec![0usize];
        for (idx, body) in objects.iter().enumerate() {
            offsets.push(doc.len());
            doc.extend_from_slice(format!("{} 0 obj\n", idx + 1).as_bytes());
            doc.extend_from_slice(body);
            doc.extend_from_slice(b"\nendobj\n");
        }
        let xref = doc.len();
        doc.extend_from_slice(format!("xref\n0 {}\n0000000000 65535 f \n", objects.len() + 1).as_bytes());
        for off in &offsets[1..] {
            doc.extend_from_slice(format!("{off:010} 00000 n \n").as_bytes());
        }
        doc.extend_from_slice(
            format!(
                "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n",
                objects.len() + 1
            )
            .as_bytes(),
        );
        doc
    }

    #[tokio::test]
    async fn extracts_legacy_fixture_flate_and_cjk_tounicode() {
        // Legacy app.test.ts pdfFixture format.
        let stream = "BT /F1 12 Tf 60 750 Td (Hello PDF World) Tj ET";
        let simple = build_pdf(&[
            b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
            b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec(),
            b"<< /Type /Page /Parent 2 0 R /Resources << /Font << /F1 4 0 R >> >> /Contents 5 0 R >>".to_vec(),
            b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_vec(),
            format!("<< /Length {} >>\nstream\n{stream}\nendstream", stream.len()).into_bytes(),
        ]);
        let text = extract_text(simple).await.unwrap();
        assert_eq!(text, "\n[1]\nHello PDF World");

        // FlateDecode stream with ToUnicode CMap (UTF-16BE CJK: 你好).
        let cmap = "1 beginbfchar\n<0001> <4F60>\nendbfchar\n1 beginbfrange\n<0002> <0002> <597D>\nendbfrange\n";
        let mut enc_content = ZlibEncoder::new(Vec::new(), Compression::default());
        enc_content
            .write_all(b"BT /F1 12 Tf [<0001> -200 <0002>] TJ ET")
            .unwrap();
        let compressed = enc_content.finish().unwrap();
        let mut stream_obj =
            format!("<< /Filter /FlateDecode /Length {} >>\nstream\n", compressed.len())
                .into_bytes();
        stream_obj.extend_from_slice(&compressed);
        stream_obj.extend_from_slice(b"\nendstream");

        let cjk = build_pdf(&[
            b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
            b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec(),
            b"<< /Type /Page /Parent 2 0 R /Resources << /Font << /F1 4 0 R >> >> /Contents 6 0 R >>".to_vec(),
            b"<< /Type /Font /Subtype /Type0 /ToUnicode 5 0 R >>".to_vec(),
            format!("<< /Length {} >>\nstream\n{cmap}\nendstream", cmap.len()).into_bytes(),
            stream_obj,
        ]);
        let cjk_text = extract_text(cjk).await.unwrap();
        assert_eq!(cjk_text, "\n[1]\n你 好");
    }

    #[tokio::test]
    async fn rejects_encrypted_pdf_and_caps_pages() {
        let encrypted = b"%PDF-1.4\n1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\ntrailer\n<< /Root 1 0 R /Encrypt 3 0 R >>\n%%EOF\n".to_vec();
        assert!(extract_text(encrypted).await.is_err());

        // 55 pages should stop at MAX_PAGES (50).
        let mut objects = vec![
            b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
            Vec::new(),
        ];
        let mut kids = String::new();
        for p in 1..=55 {
            let page_id = objects.len() + 1;
            let content_id = page_id + 1;
            kids.push_str(&format!("{page_id} 0 R "));
            objects.push(
                format!("<< /Type /Page /Parent 2 0 R /Contents {content_id} 0 R >>").into_bytes(),
            );
            let s = format!("BT (page-{p}) Tj ET");
            objects.push(
                format!("<< /Length {} >>\nstream\n{s}\nendstream", s.len()).into_bytes(),
            );
        }
        objects[1] = format!("<< /Type /Pages /Kids [{kids}] /Count 55 >>").into_bytes();
        let big = build_pdf(&objects);
        let text = extract_text(big).await.unwrap();
        assert!(text.contains("[50]\npage-50"));
        assert!(!text.contains("[51]"));
    }
}
