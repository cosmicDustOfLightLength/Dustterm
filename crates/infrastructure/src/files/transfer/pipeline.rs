//! Counts confirmed SFTP writes; the resume point moves only after a sync.

use std::collections::VecDeque;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WriteTicket(u64);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WritePipelineError {
    InvalidPolicy,
    EmptyWrite,
    PacketTooLarge,
    WindowFull,
    SequenceExhausted,
    UnexpectedAcknowledgement,
    AcknowledgementOutOfOrder,
    AcknowledgementsPending,
    NothingToSync,
    OffsetOverflow,
}

#[derive(Debug, Clone, Copy)]
struct PendingWrite {
    ticket: WriteTicket,
    bytes: u32,
}

#[derive(Debug)]
pub struct SftpWriteAckPipeline {
    confirmed_offset: u64,
    next_sequence: u64,
    packet_bytes: u32,
    window_bytes: u64,
    pending_bytes: u64,
    acknowledged_since_sync: u64,
    pending: VecDeque<PendingWrite>,
}

impl SftpWriteAckPipeline {
    pub fn new(
        confirmed_offset: u64,
        pipeline_depth: usize,
        packet_bytes: u32,
    ) -> Result<Self, WritePipelineError> {
        if pipeline_depth == 0 || packet_bytes == 0 {
            return Err(WritePipelineError::InvalidPolicy);
        }
        let window_bytes = (pipeline_depth as u64)
            .checked_mul(packet_bytes as u64)
            .ok_or(WritePipelineError::InvalidPolicy)?;
        Ok(Self {
            confirmed_offset,
            next_sequence: 1,
            packet_bytes,
            window_bytes,
            pending_bytes: 0,
            acknowledged_since_sync: 0,
            pending: VecDeque::new(),
        })
    }

    pub fn reserve_write(&mut self, bytes: u32) -> Result<WriteTicket, WritePipelineError> {
        if bytes == 0 {
            return Err(WritePipelineError::EmptyWrite);
        }
        if bytes > self.packet_bytes {
            return Err(WritePipelineError::PacketTooLarge);
        }
        let in_flight = self
            .pending_bytes
            .checked_add(self.acknowledged_since_sync)
            .ok_or(WritePipelineError::WindowFull)?;
        if in_flight
            .checked_add(bytes as u64)
            .is_none_or(|next| next > self.window_bytes)
        {
            return Err(WritePipelineError::WindowFull);
        }
        let next_sequence = self
            .next_sequence
            .checked_add(1)
            .ok_or(WritePipelineError::SequenceExhausted)?;
        let ticket = WriteTicket(self.next_sequence);
        self.next_sequence = next_sequence;
        self.pending_bytes += bytes as u64;
        self.pending.push_back(PendingWrite { ticket, bytes });
        Ok(ticket)
    }

    pub fn acknowledge(&mut self, ticket: WriteTicket) -> Result<(), WritePipelineError> {
        let Some(front) = self.pending.front().copied() else {
            return Err(WritePipelineError::UnexpectedAcknowledgement);
        };
        if front.ticket != ticket {
            return Err(WritePipelineError::AcknowledgementOutOfOrder);
        }
        self.pending.pop_front();
        self.pending_bytes -= front.bytes as u64;
        self.acknowledged_since_sync = self
            .acknowledged_since_sync
            .checked_add(front.bytes as u64)
            .ok_or(WritePipelineError::WindowFull)?;
        Ok(())
    }

    pub fn confirm_synced(&mut self) -> Result<u64, WritePipelineError> {
        if !self.pending.is_empty() {
            return Err(WritePipelineError::AcknowledgementsPending);
        }
        if self.acknowledged_since_sync == 0 {
            return Err(WritePipelineError::NothingToSync);
        }
        self.confirmed_offset = self
            .confirmed_offset
            .checked_add(self.acknowledged_since_sync)
            .ok_or(WritePipelineError::OffsetOverflow)?;
        self.acknowledged_since_sync = 0;
        Ok(self.confirmed_offset)
    }

    pub const fn confirmed_offset(&self) -> u64 {
        self.confirmed_offset
    }

    pub const fn in_flight_bytes(&self) -> u64 {
        self.pending_bytes + self.acknowledged_since_sync
    }

    pub const fn window_bytes(&self) -> u64 {
        self.window_bytes
    }
}
