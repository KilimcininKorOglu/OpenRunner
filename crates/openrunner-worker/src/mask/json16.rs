//! Reads the probe's JSON lines with strings as UTF-16 units, so a lone
//! surrogate the .NET engine produced stays readable. The probe escapes
//! every non-ASCII character, so a line is ASCII.

pub(crate) enum Json {
    Text(Vec<u16>),
    List(Vec<Json>),
    Object(Vec<(String, Json)>),
}

impl Json {
    pub(crate) fn parse(line: &str) -> Json {
        assert!(line.is_ascii(), "a probe line is ASCII");
        let mut reader = Reader {
            bytes: line.as_bytes(),
            at: 0,
        };
        reader.value()
    }

    pub(crate) fn get(&self, name: &str) -> Option<&Json> {
        match self {
            Json::Object(members) => members
                .iter()
                .find(|(key, _)| key == name)
                .map(|(_, value)| value),
            _ => None,
        }
    }

    pub(crate) fn text(&self) -> &[u16] {
        match self {
            Json::Text(units) => units,
            _ => panic!("not a string"),
        }
    }

    pub(crate) fn list(&self) -> &[Json] {
        match self {
            Json::List(items) => items,
            _ => panic!("not a list"),
        }
    }

    /// The strings of a list member, or none when the member is missing.
    pub(crate) fn strings(&self, name: &str) -> Vec<Vec<u16>> {
        self.get(name).map_or_else(Vec::new, |list| {
            list.list()
                .iter()
                .map(|item| item.text().to_vec())
                .collect()
        })
    }
}

struct Reader<'a> {
    bytes: &'a [u8],
    at: usize,
}

impl Reader<'_> {
    fn next(&mut self) -> u8 {
        let byte = self.bytes[self.at];
        self.at += 1;
        byte
    }

    fn value(&mut self) -> Json {
        match self.bytes[self.at] {
            b'{' => self.object(),
            b'[' => self.list(),
            b'"' => Json::Text(self.string()),
            other => panic!("unexpected {}", char::from(other)),
        }
    }

    fn object(&mut self) -> Json {
        self.next();
        let mut members = Vec::new();
        while self.bytes[self.at] != b'}' {
            let key = String::from_utf16(&self.string()).expect("an ASCII key");
            assert_eq!(self.next(), b':');
            members.push((key, self.value()));
            if self.bytes[self.at] == b',' {
                self.next();
            }
        }
        self.next();
        Json::Object(members)
    }

    fn list(&mut self) -> Json {
        self.next();
        let mut items = Vec::new();
        while self.bytes[self.at] != b']' {
            items.push(self.value());
            if self.bytes[self.at] == b',' {
                self.next();
            }
        }
        self.next();
        Json::List(items)
    }

    fn string(&mut self) -> Vec<u16> {
        assert_eq!(self.next(), b'"');
        let mut units = Vec::new();
        loop {
            match self.next() {
                b'"' => return units,
                b'\\' => units.push(self.escape()),
                byte => units.push(u16::from(byte)),
            }
        }
    }

    fn escape(&mut self) -> u16 {
        match self.next() {
            b'u' => {
                let hex = std::str::from_utf8(&self.bytes[self.at..self.at + 4]).expect("hex");
                self.at += 4;
                u16::from_str_radix(hex, 16).expect("four hex digits")
            }
            b'b' => 0x08,
            b'f' => 0x0C,
            b'n' => 0x0A,
            b'r' => 0x0D,
            b't' => 0x09,
            other => u16::from(other),
        }
    }
}
