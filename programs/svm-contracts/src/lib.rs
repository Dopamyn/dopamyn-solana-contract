use anchor_lang::prelude::*;
use anchor_spl::token::{self, Mint, Token, TokenAccount, Transfer};
mod constants;
use constants::RewardClaimed;
use constants::{
    GlobalState, Quest, GLOBAL_STATE_SEED, GLOBAL_STATE_SPACE, MAX_QUEST_ID_LENGTH,
    MAX_SUPPORTED_TOKEN_MINTS, QUEST_SPACE, REWARD_CLAIMED_SPACE,
};

declare_id!("5cukA1JtwmSH7gboD3X3VGfgqQ4KE6sN5PPNctKLhhh8");

#[program]
pub mod svm_contracts {
    use super::*;

    pub fn initialize(ctx: Context<Initialize>, supported_token_mints: Vec<Pubkey>) -> Result<()> {
        // Bound the vector to what GLOBAL_STATE_SPACE actually reserves; otherwise
        // serialization would overflow the account's allocated bytes.
        require!(
            supported_token_mints.len() <= MAX_SUPPORTED_TOKEN_MINTS,
            CustomError::MaxSupportedTokensReached
        );
        // Reject the default Pubkey — it's the Solana analogue of address(0) and
        // would silently whitelist "no mint".
        for mint in supported_token_mints.iter() {
            require!(*mint != Pubkey::default(), CustomError::InvalidAddress);
        }

        let global_state = &mut ctx.accounts.global_state;
        global_state.owner = ctx.accounts.owner.key();
        global_state.paused = false;
        global_state.supported_token_mints = supported_token_mints;
        global_state.quest_count = 0;
        Ok(())
    }

    pub fn create_quest(
        ctx: Context<CreateQuest>,
        id: String,
        amount: u64,
        deadline: i64,
        max_winners: u32,
    ) -> Result<()> {
        require!(
            !ctx.accounts.global_state.paused,
            CustomError::ContractPaused
        );
        require!(
            ctx.accounts
                .global_state
                .supported_token_mints
                .contains(&ctx.accounts.token_mint.key()),
            CustomError::UnsupportedTokenMint
        );

        // Mirror QuestManager.sol input validation: amount/winners > 0, deadline in the future.
        require!(amount > 0, CustomError::InvalidAmount);
        require!(max_winners > 0, CustomError::InvalidMaxWinners);
        let now = Clock::get()?.unix_timestamp;
        require!(deadline > now, CustomError::InvalidDeadline);

        // Quest.id is stored inside an account whose space was allocated as
        // STRING_LENGTH_SIZE + MAX_QUEST_ID_LENGTH. A longer id would push the
        // account's borsh-serialized payload past its rent allocation.
        require!(!id.is_empty(), CustomError::InvalidQuestId);
        require!(
            id.len() <= MAX_QUEST_ID_LENGTH,
            CustomError::InvalidQuestId
        );

        let quest = &mut ctx.accounts.quest;
        quest.id = id.clone();
        quest.creator = ctx.accounts.creator.key();
        quest.token_mint = ctx.accounts.token_mint.key();
        quest.escrow_account = ctx.accounts.escrow_account.key();
        quest.amount = amount;
        quest.deadline = deadline;
        quest.is_active = true;
        quest.total_winners = 0;
        quest.total_reward_distributed = 0;
        quest.max_winners = max_winners;

        // Transfer tokens from creator to escrow account
        let transfer_ctx = CpiContext::new(
            ctx.accounts.token_program.to_account_info(),
            Transfer {
                from: ctx.accounts.creator_token_account.to_account_info(),
                to: ctx.accounts.escrow_account.to_account_info(),
                authority: ctx.accounts.creator.to_account_info(),
            },
        );
        token::transfer(transfer_ctx, amount)?;

        let global_state = &mut ctx.accounts.global_state;
        global_state.quest_count = global_state.quest_count.saturating_add(1);

        Ok(())
    }

    pub fn get_quest_info(ctx: Context<GetQuestInfo>) -> Result<Quest> {
        Ok((*ctx.accounts.quest).clone())
    }

    pub fn get_all_quests(ctx: Context<GetAllQuests>) -> Result<Vec<String>> {
        let global_state = &ctx.accounts.global_state;
        // NOTE: quests changed to Vec<Pubkey> for consistency. 
        // This function is deprecated; prefer fetching quest accounts directly client-side.
        Ok(Vec::new())
    }

    pub fn cancel_quest(ctx: Context<CancelQuest>) -> Result<()> {
        // Mirror QuestManager.sol whenNotPaused on cancel.
        require!(
            !ctx.accounts.global_state.paused,
            CustomError::ContractPaused
        );

        let quest = &mut ctx.accounts.quest;
        require!(quest.is_active, CustomError::QuestNotActive);

        // Match topUpQuest's "creator or admin" policy from QuestManager.sol so
        // ops can cancel a misbehaving quest without coordinating with the creator.
        let caller = ctx.accounts.creator.key();
        require!(
            caller == quest.creator || caller == ctx.accounts.global_state.owner,
            CustomError::UnauthorizedCancellation
        );

        // Refund from bookkeeping, not raw escrow balance — this is what the EVM
        // contract does and it protects against any accidental "extra" tokens
        // sitting in the escrow ATA from being swept on cancel.
        let refund_amount = quest
            .amount
            .checked_sub(quest.total_reward_distributed)
            .ok_or(CustomError::ArithmeticOverflow)?;

        // Close out the quest BEFORE transferring (CEI). Setting amount equal to
        // total_reward_distributed also blocks a follow-up claim_remaining_reward
        // from ever computing a non-zero remainder against this quest.
        quest.is_active = false;
        quest.amount = quest.total_reward_distributed;

        if refund_amount > 0 {
            let signer_seeds: &[&[&[u8]]] = &[&[GLOBAL_STATE_SEED, &[ctx.bumps.global_state]]];
            let transfer_ctx = CpiContext::new_with_signer(
                ctx.accounts.token_program.to_account_info(),
                Transfer {
                    from: ctx.accounts.escrow_account.to_account_info(),
                    to: ctx.accounts.creator_token_account.to_account_info(),
                    authority: ctx.accounts.global_state.to_account_info(),
                },
                signer_seeds,
            );
            token::transfer(transfer_ctx, refund_amount)?;
        }

        Ok(())
    }

    pub fn update_quest_status(ctx: Context<UpdateQuestStatus>, is_active: bool) -> Result<()> {
        require!(
            ctx.accounts.owner.key() == ctx.accounts.global_state.owner,
            CustomError::UnauthorizedStatusUpdate
        );

        let quest = &mut ctx.accounts.quest;
        quest.is_active = is_active;
        Ok(())
    }

    pub fn add_supported_token(ctx: Context<ModifyToken>) -> Result<()> {
        require!(
            ctx.accounts.owner.key() == ctx.accounts.global_state.owner,
            CustomError::UnauthorizedTokenModification
        );

        let global_state = &mut ctx.accounts.global_state;
        let token_mint = ctx.accounts.token_mint.key();

        // Solana-specific: GLOBAL_STATE_SPACE only reserves room for
        // MAX_SUPPORTED_TOKEN_MINTS pubkeys. Without this gate a push beyond the
        // budget would either re-alloc unexpectedly or fail at serialization.
        require!(
            global_state.supported_token_mints.len() < MAX_SUPPORTED_TOKEN_MINTS,
            CustomError::MaxSupportedTokensReached
        );
        require!(token_mint != Pubkey::default(), CustomError::InvalidAddress);

        require!(
            !global_state.supported_token_mints.contains(&token_mint),
            CustomError::TokenAlreadySupported
        );

        global_state.supported_token_mints.push(token_mint);
        Ok(())
    }

    pub fn remove_supported_token(ctx: Context<ModifyToken>) -> Result<()> {
        require!(
            ctx.accounts.owner.key() == ctx.accounts.global_state.owner,
            CustomError::UnauthorizedTokenModification
        );

        let global_state = &mut ctx.accounts.global_state;
        let token_mint = ctx.accounts.token_mint.key();

        let position = global_state
            .supported_token_mints
            .iter()
            .position(|x| *x == token_mint)
            .ok_or(CustomError::TokenNotFound)?;

        global_state.supported_token_mints.remove(position);
        Ok(())
    }

    pub fn pause(ctx: Context<PauseContract>) -> Result<()> {
        require!(
            ctx.accounts.owner.key() == ctx.accounts.global_state.owner,
            CustomError::UnauthorizedPauseAction
        );

        let global_state = &mut ctx.accounts.global_state;
        require!(!global_state.paused, CustomError::AlreadyPaused);

        global_state.paused = true;
        Ok(())
    }

    pub fn unpause(ctx: Context<PauseContract>) -> Result<()> {
        require!(
            ctx.accounts.owner.key() == ctx.accounts.global_state.owner,
            CustomError::UnauthorizedPauseAction
        );

        let global_state = &mut ctx.accounts.global_state;
        require!(global_state.paused, CustomError::AlreadyUnpaused);

        global_state.paused = false;
        Ok(())
    }

    pub fn set_owner(ctx: Context<SetOwner>, new_owner: Pubkey) -> Result<()> {
        // Only current owner can rotate ownership
        require!(
            ctx.accounts.current_owner.key() == ctx.accounts.global_state.owner,
            CustomError::UnauthorizedRewardAction
        );
        // Reject the default Pubkey — handing ownership to it would brick every
        // owner-gated instruction (cf. OZ Ownable rejecting address(0)).
        require!(new_owner != Pubkey::default(), CustomError::InvalidAddress);

        let global_state = &mut ctx.accounts.global_state;
        global_state.owner = new_owner;
        Ok(())
    }

    pub fn send_reward(ctx: Context<SendReward>, reward_amount: u64) -> Result<()> {
        require!(
            !ctx.accounts.global_state.paused,
            CustomError::ContractPaused
        );
        require!(
            ctx.accounts.owner.key() == ctx.accounts.global_state.owner,
            CustomError::UnauthorizedRewardAction
        );

        // Don't let a zero-amount call burn a winner slot or create an empty
        // reward_claimed PDA (matches QuestManager.sol totalRewardAmount > 0).
        require!(reward_amount > 0, CustomError::InvalidAmount);

        let quest = &mut ctx.accounts.quest;
        require!(quest.is_active, CustomError::QuestNotActive);
        // Use checked_add against u64 overflow before comparing to quest.amount.
        let new_distributed = quest
            .total_reward_distributed
            .checked_add(reward_amount)
            .ok_or(CustomError::ArithmeticOverflow)?;
        require!(
            new_distributed <= quest.amount,
            CustomError::InsufficientRewardBalance
        );
        require!(
            quest.total_winners < quest.max_winners,
            CustomError::MaxWinnersReached
        );

        // Validate winner token account (ATA) exists and is correct
        // This provides clear error messages for missing ATAs before attempting transfer
        let winner_token = &ctx.accounts.winner_token_account;
        require!(
            winner_token.mint == quest.token_mint,
            CustomError::MissingAssociatedTokenAccount
        );
        require!(
            winner_token.owner == ctx.accounts.winner.key(),
            CustomError::MissingAssociatedTokenAccount
        );

        // Check if winner has already claimed reward
        let reward_claimed_pda = &mut ctx.accounts.reward_claimed;
        require!(!reward_claimed_pda.claimed, CustomError::AlreadyRewarded);

        // Update quest state (checked arithmetic, computed above).
        quest.total_reward_distributed = new_distributed;
        quest.total_winners = quest
            .total_winners
            .checked_add(1)
            .ok_or(CustomError::ArithmeticOverflow)?;

        // Initialize reward claimed account
        // Note: quest.id is String, but RewardClaimed.quest stores Pubkey for consistency
        reward_claimed_pda.quest = ctx.accounts.quest.key(); // Using quest.key() (Pubkey) instead of quest.id (String)
        reward_claimed_pda.winner = ctx.accounts.winner.key();
        reward_claimed_pda.reward_amount = reward_amount;
        reward_claimed_pda.claimed = true;

        // Transfer reward tokens from escrow to winner
        let signer_seeds: &[&[&[u8]]] = &[&[GLOBAL_STATE_SEED, &[ctx.bumps.global_state]]];
        let transfer_ctx = CpiContext::new_with_signer(
            ctx.accounts.token_program.to_account_info(),
            Transfer {
                from: ctx.accounts.escrow_account.to_account_info(),
                to: ctx.accounts.winner_token_account.to_account_info(),
                authority: ctx.accounts.global_state.to_account_info(),
            },
            signer_seeds,
        );
        token::transfer(transfer_ctx, reward_amount)?;

        Ok(())
    }

    pub fn claim_remaining_reward(ctx: Context<ClaimRemainingReward>) -> Result<()> {
        require!(
            !ctx.accounts.global_state.paused,
            CustomError::ContractPaused
        );

        let quest = &mut ctx.accounts.quest;

        // Only quest creator or admin can call this function
        require!(
            quest.creator == ctx.accounts.claimer.key()
                || ctx.accounts.claimer.key() == ctx.accounts.global_state.owner,
            CustomError::UnauthorizedWithdrawal
        );

        // Quest must be inactive (ended)
        require!(!quest.is_active, CustomError::QuestNotActive);

        // Must wait 1 week after quest deadline (7 days = 604800 seconds).
        // checked_add against an attacker-controlled deadline value to avoid
        // wraparound in i64 arithmetic.
        let current_timestamp = Clock::get()?.unix_timestamp;
        let unlock_at = quest
            .deadline
            .checked_add(604800)
            .ok_or(CustomError::ArithmeticOverflow)?;
        require!(
            current_timestamp >= unlock_at,
            CustomError::WithdrawalTooEarly
        );

        // Calculate remaining unclaimed amount with checked_sub (defensive: a
        // cancelled quest now zeroes this out, so this is also our second line
        // of defence against a post-cancel double-withdraw).
        let remaining_amount = quest
            .amount
            .checked_sub(quest.total_reward_distributed)
            .ok_or(CustomError::ArithmeticOverflow)?;
        require!(remaining_amount > 0, CustomError::NoTokensToWithdraw);

        // Update the quest to prevent double claiming by setting amount to distributed amount
        quest.amount = quest.total_reward_distributed;

        // Transfer remaining tokens to creator
        let signer_seeds: &[&[&[u8]]] = &[&[GLOBAL_STATE_SEED, &[ctx.bumps.global_state]]];
        let transfer_ctx = CpiContext::new_with_signer(
            ctx.accounts.token_program.to_account_info(),
            Transfer {
                from: ctx.accounts.escrow_account.to_account_info(),
                to: ctx.accounts.creator_token_account.to_account_info(),
                authority: ctx.accounts.global_state.to_account_info(),
            },
            signer_seeds,
        );
        token::transfer(transfer_ctx, remaining_amount)?;

        Ok(())
    }
}

#[error_code]
pub enum CustomError {
    #[msg("Contract is paused")]
    ContractPaused,
    #[msg("Unsupported token mint")]
    UnsupportedTokenMint,
    #[msg("Unauthorized cancellation")]
    UnauthorizedCancellation,
    #[msg("Quest is not active")]
    QuestNotActive,
    #[msg("Quest already cancelled")]
    QuestAlreadyCancelled,
    #[msg("Unauthorized status update")]
    UnauthorizedStatusUpdate,
    #[msg("Unauthorized token modification")]
    UnauthorizedTokenModification,
    #[msg("Token already supported")]
    TokenAlreadySupported,
    #[msg("Token not found")]
    TokenNotFound,
    #[msg("Unauthorized pause action")]
    UnauthorizedPauseAction,
    #[msg("Already paused")]
    AlreadyPaused,
    #[msg("Already unpaused")]
    AlreadyUnpaused,
    #[msg("Unauthorized reward action")]
    UnauthorizedRewardAction,
    #[msg("Insufficient reward balance")]
    InsufficientRewardBalance,
    #[msg("Max winners limit reached")]
    MaxWinnersReached,
    #[msg("Winner has already been rewarded")]
    AlreadyRewarded,
    #[msg("Unauthorized withdrawal")]
    UnauthorizedWithdrawal,
    #[msg("No tokens to withdraw")]
    NoTokensToWithdraw,
    #[msg("Must wait 1 week after quest deadline")]
    WithdrawalTooEarly,
    #[msg("Missing associated token account (ATA) for the provided owner/mint. Please create the ATA before sending rewards.")]
    MissingAssociatedTokenAccount,
    #[msg("Amount must be greater than zero")]
    InvalidAmount,
    #[msg("Deadline must be in the future")]
    InvalidDeadline,
    #[msg("Max winners must be greater than zero")]
    InvalidMaxWinners,
    #[msg("Quest id is empty or exceeds the maximum allowed length")]
    InvalidQuestId,
    #[msg("Cannot exceed the maximum number of supported token mints")]
    MaxSupportedTokensReached,
    #[msg("Address cannot be the default/zero Pubkey")]
    InvalidAddress,
    #[msg("Arithmetic overflow or underflow")]
    ArithmeticOverflow,
}

#[derive(Accounts)]
pub struct Initialize<'info> {
    #[account(mut)]
    pub owner: Signer<'info>,
    #[account(
        init,
        payer = owner,
        space = GLOBAL_STATE_SPACE,
        seeds = [GLOBAL_STATE_SEED],
        bump
    )]
    pub global_state: Account<'info, GlobalState>,
    pub system_program: Program<'info, System>,
}

#[derive(Accounts)]
pub struct CreateQuest<'info> {
    #[account(mut)]
    pub creator: Signer<'info>,
    #[account(mut)]
    pub global_state: Account<'info, GlobalState>,
    pub token_mint: Account<'info, Mint>,
    pub token_program: Program<'info, Token>,
    #[account(
        init,
        payer = creator,
        seeds = [b"escrow", quest.key().as_ref()],
        bump,
        token::mint = token_mint,
        token::authority = global_state,
    )]
    pub escrow_account: Account<'info, TokenAccount>,
    #[account(
        mut,
        constraint = creator_token_account.mint == token_mint.key(),
        constraint = creator_token_account.owner == creator.key()
    )]
    pub creator_token_account: Account<'info, TokenAccount>,
    #[account(
        init,
        payer = creator,
        space = QUEST_SPACE
    )]
    pub quest: Account<'info, Quest>,
    pub system_program: Program<'info, System>,
    pub rent: Sysvar<'info, Rent>,
}

#[derive(Accounts)]
pub struct GetQuestInfo<'info> {
    pub quest: Account<'info, Quest>,
}

#[derive(Accounts)]
pub struct GetAllQuests<'info> {
    pub global_state: Account<'info, GlobalState>,
}

#[derive(Accounts)]
pub struct CancelQuest<'info> {
    // `creator` is the transaction signer; with the new policy it may be either
    // the quest creator or the global owner. The body verifies which.
    #[account(mut)]
    pub creator: Signer<'info>,
    #[account(
        mut,
        seeds = [GLOBAL_STATE_SEED],
        bump,
    )]
    pub global_state: Account<'info, GlobalState>,
    #[account(mut)]
    pub quest: Account<'info, Quest>,
    #[account(
        mut,
        constraint = escrow_account.mint == quest.token_mint,
        constraint = escrow_account.owner == global_state.key()
    )]
    pub escrow_account: Account<'info, TokenAccount>,
    // Refund destination is pinned to the quest creator's ATA regardless of
    // who signs — matches QuestManager.sol which always sends to q.creator.
    #[account(
        mut,
        constraint = creator_token_account.mint == quest.token_mint,
        constraint = creator_token_account.owner == quest.creator
    )]
    pub creator_token_account: Account<'info, TokenAccount>,
    pub token_program: Program<'info, Token>,
}

#[derive(Accounts)]
pub struct UpdateQuestStatus<'info> {
    #[account(mut)]
    pub owner: Signer<'info>,
    #[account(mut)]
    pub global_state: Account<'info, GlobalState>,
    #[account(mut)]
    pub quest: Account<'info, Quest>,
}

#[derive(Accounts)]
pub struct ModifyToken<'info> {
    #[account(mut)]
    pub owner: Signer<'info>,
    #[account(mut)]
    pub global_state: Account<'info, GlobalState>,
    pub token_mint: Account<'info, Mint>,
}

#[derive(Accounts)]
pub struct PauseContract<'info> {
    #[account(mut)]
    pub owner: Signer<'info>,
    #[account(mut)]
    pub global_state: Account<'info, GlobalState>,
}

#[derive(Accounts)]
pub struct SendReward<'info> {
    #[account(mut)]
    pub owner: Signer<'info>,
    #[account(
        mut,
        seeds = [GLOBAL_STATE_SEED],
        bump,
    )]
    pub global_state: Account<'info, GlobalState>,
    #[account(mut)]
    pub quest: Account<'info, Quest>,
    #[account(
        mut,
        constraint = escrow_account.mint == quest.token_mint,
        constraint = escrow_account.owner == global_state.key()
    )]
    pub escrow_account: Account<'info, TokenAccount>,
    /// CHECK: Winner account is safe because we only use it as a key for PDA derivation and token account verification
    pub winner: AccountInfo<'info>,
    #[account(
        mut,
        constraint = winner_token_account.mint == quest.token_mint,
        constraint = winner_token_account.owner == winner.key()
    )]
    pub winner_token_account: Account<'info, TokenAccount>,
    #[account(
        init,
        payer = owner,
        space = REWARD_CLAIMED_SPACE,
        seeds = [b"reward_claimed", quest.key().as_ref(), winner.key().as_ref()],
        bump
    )]
    pub reward_claimed: Account<'info, RewardClaimed>,
    pub token_program: Program<'info, Token>,
    pub system_program: Program<'info, System>,
}

#[derive(Accounts)]
pub struct SetOwner<'info> {
    #[account(mut)]
    pub current_owner: Signer<'info>,
    #[account(
        mut,
        seeds = [GLOBAL_STATE_SEED],
        bump,
    )]
    pub global_state: Account<'info, GlobalState>,
}

#[derive(Accounts)]
pub struct ClaimRemainingReward<'info> {
    #[account(mut)]
    pub claimer: Signer<'info>,
    #[account(
        mut,
        seeds = [GLOBAL_STATE_SEED],
        bump,
    )]
    pub global_state: Account<'info, GlobalState>,
    #[account(mut)]
    pub quest: Account<'info, Quest>,
    #[account(
        mut,
        constraint = escrow_account.mint == quest.token_mint,
        constraint = escrow_account.owner == global_state.key()
    )]
    pub escrow_account: Account<'info, TokenAccount>,
    #[account(
        mut,
        constraint = creator_token_account.mint == quest.token_mint,
        constraint = creator_token_account.owner == quest.creator
    )]
    pub creator_token_account: Account<'info, TokenAccount>,
    pub token_program: Program<'info, Token>,
}
