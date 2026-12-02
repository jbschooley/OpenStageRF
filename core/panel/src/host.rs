// SPDX-License-Identifier: AGPL-3.0-or-later
//! Transport-independent host adapter. The caller supplies an I2C controller with bounded
//! transfer timeouts, and maps key events into the existing UI/control API. No radio code.
use crate::*;
use embedded_hal_async::i2c::I2c;

#[derive(Debug, PartialEq, Eq)]
pub enum HostError<E> {
    Bus(E),
    Protocol,
    Readback,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Event {
    pub sequence: u16,
    pub code: u8,
    pub age_ms: u16,
}

pub struct Host {
    session: u32,
    last_event: Option<u16>,
}
impl Host {
    /// Use a new nonzero session per host boot/attachment. Not an authentication key.
    pub fn new(session: u32) -> Self {
        assert!(session != 0);
        Self {
            session,
            last_event: None,
        }
    }
    pub fn page(&self, sequence: u32) -> Page {
        Page::new(self.session, sequence)
    }
    async fn read<I: I2c>(
        &self,
        bus: &mut I,
        register: u8,
    ) -> Result<[u8; 16], HostError<I::Error>> {
        let mut out = [0; 16];
        bus.write_read(ADDRESS, &[register], &mut out)
            .await
            .map_err(HostError::Bus)?;
        if crc16(&out[..14]) != u16::from_le_bytes([out[14], out[15]]) {
            return Err(HostError::Protocol);
        }
        Ok(out)
    }
    pub async fn identify<I: I2c>(&self, bus: &mut I) -> Result<[u8; 16], HostError<I::Error>> {
        let out = self.read(bus, IDENT).await?;
        if &out[..4] != b"OSFP" || out[4] != 1 {
            return Err(HostError::Protocol);
        }
        Ok(out)
    }
    /// A fresh sequence is required even for identical pages (heartbeat). Publication is atomic.
    /// An uncertain I2C commit may have succeeded: inspect identity/readback before another page.
    pub async fn publish<I: I2c>(
        &self,
        bus: &mut I,
        page: &Page,
    ) -> Result<(), HostError<I::Error>> {
        if !page.valid() || page.session() != self.session {
            return Err(HostError::Protocol);
        }
        let before = self.identify(bus).await?;
        bus.write(ADDRESS, &[BEGIN]).await.map_err(HostError::Bus)?;
        for (i, data) in page.bytes.chunks(CHUNK).enumerate() {
            let mut packet = [0; CHUNK + 2];
            packet[0] = DATA;
            packet[1] = i as u8;
            packet[2..].copy_from_slice(data);
            bus.write(ADDRESS, &packet).await.map_err(HostError::Bus)?;
        }
        let crc = crc16(&page.bytes).to_le_bytes();
        bus.write(ADDRESS, &[COMMIT, crc[0], crc[1]])
            .await
            .map_err(HostError::Bus)?;
        let id = self.identify(bus).await?;
        if id[8..10] != before[8..10]
            || u32::from_le_bytes(id[10..14].try_into().unwrap()) != page.sequence()
        {
            return Err(HostError::Readback);
        }
        Ok(())
    }
    /// Remember before dispatch, so a lost ACK cannot repeat a button action. Events are
    /// UI inputs, not queued device patches. Application failure requires a new press.
    pub async fn poll<I: I2c>(
        &mut self,
        bus: &mut I,
    ) -> Result<Option<Event>, HostError<I::Error>> {
        let out = self.read(bus, EVENT).await?;
        let sequence = u16::from_le_bytes([out[0], out[1]]);
        if sequence == 0 {
            return Ok(None);
        }
        let code = out[2];
        let age_ms = u16::from_le_bytes([out[3], out[4]]);
        let session = u32::from_le_bytes(out[5..9].try_into().unwrap());
        if !(1..=9).contains(&(code & 0x7f))
            || session != self.session
            || age_ms as u32 >= EVENT_TTL_MS
        {
            return Err(HostError::Protocol);
        }
        if self.last_event.map_or(false, |last| {
            let delta = sequence.wrapping_sub(last);
            delta == 0 || delta >= 0x8000
        }) {
            self.ack(bus, sequence).await?;
            return Ok(None);
        }
        self.last_event = Some(sequence);
        Ok(Some(Event {
            sequence,
            code,
            age_ms,
        }))
    }
    /// Call after handling (or explicitly rejecting) the event. Reads don't drain the FIFO.
    pub async fn ack<I: I2c>(&self, bus: &mut I, sequence: u16) -> Result<(), HostError<I::Error>> {
        let seq = sequence.to_le_bytes();
        bus.write(ADDRESS, &[ACK, seq[0], seq[1]])
            .await
            .map_err(HostError::Bus)
    }
}

#[cfg(test)]
mod tests {
    extern crate std;
    use super::*;
    use std::{
        boxed::Box,
        task::{Context, Poll, Waker},
    };
    fn run<F: core::future::Future>(future: F) -> F::Output {
        let mut future = Box::pin(future);
        let mut cx = Context::from_waker(Waker::noop());
        match future.as_mut().poll(&mut cx) {
            Poll::Ready(v) => v,
            Poll::Pending => panic!("mock never blocks"),
        }
    }
    struct Mock {
        panel: Panel,
        now: u32,
    }
    impl embedded_hal_async::i2c::ErrorType for Mock {
        type Error = core::convert::Infallible;
    }
    impl I2c for Mock {
        async fn transaction(
            &mut self,
            address: u8,
            operations: &mut [embedded_hal_async::i2c::Operation<'_>],
        ) -> Result<(), Self::Error> {
            assert_eq!(address, ADDRESS);
            for op in operations {
                match op {
                    embedded_hal_async::i2c::Operation::Write(data) => {
                        let _ = self.panel.write(data, self.now);
                    }
                    embedded_hal_async::i2c::Operation::Read(data) => {
                        data.copy_from_slice(&self.panel.read(self.now))
                    }
                }
            }
            Ok(())
        }
    }
    #[test]
    fn host_panel_roundtrip_and_lost_ack_dedup() {
        let mut bus = Mock {
            panel: Panel::new(),
            now: 100,
        };
        let mut host = Host::new(1000);
        let mut page = host.page(1);
        page.set_row(0, 0xffff, "Rack - simulator").unwrap();
        run(host.publish(&mut bus, &page)).unwrap();
        assert_eq!(bus.panel.page.row(0).1, "Rack - simulator");
        bus.panel.input(5, 100);
        let event = run(host.poll(&mut bus)).unwrap().unwrap();
        assert_eq!(event.code, 5);
        // Pretend the caller's ACK was lost. A repeated read is acknowledged, never redispatched.
        assert_eq!(run(host.poll(&mut bus)).unwrap(), None);
        assert!(!bus.panel.interrupt());
        assert_eq!(run(host.publish(&mut bus, &page)), Err(HostError::Readback));
    }
}
