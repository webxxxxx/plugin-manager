use std::io::Write;

use crate::flow::event::{Event, EventKind};
use crate::platform::clock::iso8601;

use super::super::config::FsyncMode;
use super::super::Error;
use super::JournalWriter;

impl JournalWriter {
    /// 一次校验并写入一组事件：任何一条超上限都在第一条写盘前失败。
    ///
    /// 行仍先拼成一个缓冲区再单次写入；I/O 失败后 writer 和 `append` 一样中毒，
    /// 调用方必须停止写入并重开 journal。
    pub fn append_batch(
        &mut self,
        kinds: Vec<EventKind>,
        epoch_ms: u64,
    ) -> Result<Vec<Event>, Error> {
        if self.poisoned {
            return Err(Error::Poisoned);
        }
        if kinds.is_empty() {
            return Ok(Vec::new());
        }
        let at = iso8601(epoch_ms);
        let mut events = Vec::with_capacity(kinds.len());
        let mut lines = Vec::with_capacity(kinds.len());
        let mut total = 0usize;
        let mut barrier = false;
        for (index, kind) in kinds.into_iter().enumerate() {
            let event = Event::new(
                self.next_seq + index as u64,
                at.clone(),
                self.run.clone(),
                kind,
            );
            let mut line = serde_json::to_vec(&event).map_err(|error| {
                Error::Io(std::io::Error::new(std::io::ErrorKind::InvalidData, error))
            })?;
            if line.len() > self.max_event_bytes {
                return Err(Error::EventTooLarge {
                    bytes: line.len(),
                    max: self.max_event_bytes,
                });
            }
            barrier |= event.is_barrier();
            line.push(b'\n');
            total += line.len();
            lines.push(line);
            events.push(event);
        }
        let mut buffer = Vec::with_capacity(total);
        for line in lines {
            buffer.extend_from_slice(&line);
        }
        if let Err(error) = self.file.write_all(&buffer) {
            self.poisoned = true;
            return Err(Error::Io(error));
        }
        let count = events.len() as u64;
        self.next_seq += count;
        self.events += count;
        self.bytes += total as u64;
        self.dirty = true;
        self.note_hit();
        if self.config.fsync == FsyncMode::Event && barrier {
            if let Err(error) = self.file.sync_data() {
                self.poisoned = true;
                return Err(Error::Io(error));
            }
            self.dirty = false;
            #[cfg(debug_assertions)]
            crate::platform::test_fault::record_fsync(&self.path);
        }
        Ok(events)
    }
}
