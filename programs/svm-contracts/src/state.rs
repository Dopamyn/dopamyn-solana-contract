use anchor_lang::prelude::*;

pub const CONFIG_SEED: &[u8] = b"config";
pub const VAULT_SEED: &[u8] = b"vault";
pub const QUEST_SEED: &[u8] = b"quest";

pub const MAX_QUEST_ID_LEN: usize = 32;
pub const MAX_SUPPORTED_MINTS: usize = 5;
// Solana account size limit is 10KB; keep headroom under that cap.
pub const MAX_WINNERS_CAP: u16 = 200;
pub const MAX_REFERRERS_PER_TX: usize = 50;

#[repr(u8)]
#[derive(AnchorSerialize, AnchorDeserialize, Clone, Copy, PartialEq, Eq)]
pub enum QuestStatus {
    Active = 0,
    Ended = 1,
    Cancelled = 2,
}

impl QuestStatus {
    pub fn from_u8(value: u8) -> Result<Self> {
        match value {
            0 => Ok(QuestStatus::Active),
            1 => Ok(QuestStatus::Ended),
            2 => Ok(QuestStatus::Cancelled),
            _ => err!(crate::CustomError::InvalidQuestStatus),
        }
    }
}

#[account]
pub struct Config {
    pub owner: Pubkey,
    pub paused: bool,
    pub bump: u8,
    pub quest_count: u32,
    pub supported_mints: Vec<Pubkey>,
}

impl Config {
    // Includes 8-byte account discriminator (Anchor 0.32+).
    pub const SPACE: usize = 8 + 32 + 1 + 1 + 4 + 4 + (32 * MAX_SUPPORTED_MINTS);
}

#[account]
pub struct Quest {
    pub bump: u8,
    pub creator: Pubkey,
    pub token_mint: Pubkey,
    pub amount: u64,
    pub distributed: u64,
    pub deadline: i64,
    pub max_winners: u16,
    pub winner_count: u16,
    pub status: u8,
    pub winners: Vec<Pubkey>,
    pub winner_amounts: Vec<u64>,
}

impl Quest {
    pub const BASE_SPACE: usize = 1 + 32 + 32 + 8 + 8 + 8 + 2 + 2 + 1 + 4 + 4;

    pub fn space(cap: u16) -> usize {
        let cap = cap as usize;
        // Includes 8-byte account discriminator (Anchor 0.32+).
        8 + Self::BASE_SPACE + (32 * cap) + (8 * cap)
    }

    pub fn status(&self) -> Result<QuestStatus> {
        QuestStatus::from_u8(self.status)
    }

    pub fn set_status(&mut self, status: QuestStatus) {
        self.status = status as u8;
    }

    pub fn winner_index(&self, winner: &Pubkey) -> Option<usize> {
        self.winners
            .iter()
            .take(self.winner_count as usize)
            .position(|w| w == winner)
    }

    pub fn has_winner(&self, winner: &Pubkey) -> bool {
        self.winner_index(winner).is_some()
    }

    pub fn reward_amount_claimed(&self, winner: &Pubkey) -> u64 {
        self.winner_index(winner)
            .map(|idx| self.winner_amounts[idx])
            .unwrap_or(0)
    }

    pub fn record_main_winner_payout(
        &mut self,
        winner: Pubkey,
        amount: u64,
        skip_claimed_check: bool,
    ) -> Result<()> {
        require!(amount > 0, crate::CustomError::InvalidAmount);

        if let Some(idx) = self.winner_index(&winner) {
            require!(skip_claimed_check, crate::CustomError::AlreadyRewarded);
            self.winner_amounts[idx] = self
                .winner_amounts
                .get(idx)
                .copied()
                .unwrap_or(0)
                .checked_add(amount)
                .ok_or(crate::CustomError::ArithmeticOverflow)?;
            return Ok(());
        }

        require!(
            self.winner_count < self.max_winners,
            crate::CustomError::MaxWinnersReached
        );

        let idx = self.winner_count as usize;
        self.winners[idx] = winner;
        self.winner_amounts[idx] = amount;
        self.winner_count = self
            .winner_count
            .checked_add(1)
            .ok_or(crate::CustomError::ArithmeticOverflow)?;
        Ok(())
    }

    pub fn remaining_escrow(&self) -> Result<u64> {
        self.amount
            .checked_sub(self.distributed)
            .ok_or(crate::CustomError::ArithmeticOverflow.into())
    }
}
