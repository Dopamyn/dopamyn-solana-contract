use anchor_lang::prelude::*;
use anchor_spl::token::{self, Mint, Token, TokenAccount, Transfer};

mod state;
use state::{
    Config, Quest, QuestStatus, CONFIG_SEED, MAX_QUEST_ID_LEN, MAX_REFERRERS_PER_TX,
    MAX_SUPPORTED_MINTS, MAX_WINNERS_CAP, QUEST_SEED, VAULT_SEED,
};

declare_id!("43WFykSJXAnxbqRmBEfj2RwQCi2oiacB9TYTVzmubGAx");

#[program]
pub mod svm_contracts {
    use super::*;

    pub fn initialize(ctx: Context<Initialize>) -> Result<()> {
        let config = &mut ctx.accounts.config;
        config.owner = ctx.accounts.owner.key();
        config.paused = false;
        config.bump = ctx.bumps.config;
        config.supported_mints = Vec::new();
        Ok(())
    }

    pub fn init_vault(ctx: Context<InitVault>) -> Result<()> {
        require!(
            ctx.accounts.owner.key() == ctx.accounts.config.owner,
            CustomError::Unauthorized
        );

        let mint = ctx.accounts.token_mint.key();
        let config = &mut ctx.accounts.config;

        require!(
            config.supported_mints.len() < MAX_SUPPORTED_MINTS,
            CustomError::MaxSupportedMintsReached
        );
        require!(mint != Pubkey::default(), CustomError::InvalidAddress);
        require!(
            !config.supported_mints.contains(&mint),
            CustomError::MintAlreadySupported
        );

        config.supported_mints.push(mint);
        emit!(VaultInitialized {
            mint,
            vault: ctx.accounts.vault.key(),
        });
        Ok(())
    }

    pub fn create_quest(
        ctx: Context<CreateQuest>,
        quest_id: String,
        amount: u64,
        deadline: i64,
        max_winners: u16,
    ) -> Result<()> {
        // `max_winners` is also used by the account `init` space calculation.
        require!(!ctx.accounts.config.paused, CustomError::ContractPaused);
        require_supported_mint(&ctx.accounts.config, &ctx.accounts.token_mint.key())?;
        validate_quest_id(&quest_id)?;
        require!(amount > 0, CustomError::InvalidAmount);
        require!(max_winners > 0, CustomError::InvalidMaxWinners);
        require!(max_winners <= MAX_WINNERS_CAP, CustomError::InvalidMaxWinners);

        let now = Clock::get()?.unix_timestamp;
        require!(deadline > now, CustomError::InvalidDeadline);

        let quest = &mut ctx.accounts.quest;
        quest.bump = ctx.bumps.quest;
        quest.creator = ctx.accounts.creator.key();
        quest.token_mint = ctx.accounts.token_mint.key();
        quest.amount = amount;
        quest.distributed = 0;
        quest.deadline = deadline;
        quest.max_winners = max_winners;
        quest.winner_count = 0;
        quest.set_status(QuestStatus::Active);
        quest.winners = vec![Pubkey::default(); max_winners as usize];
        quest.winner_amounts = vec![0u64; max_winners as usize];

        let transfer_ctx = CpiContext::new(
            ctx.accounts.token_program.to_account_info(),
            Transfer {
                from: ctx.accounts.creator_token_account.to_account_info(),
                to: ctx.accounts.vault.to_account_info(),
                authority: ctx.accounts.creator.to_account_info(),
            },
        );
        token::transfer(transfer_ctx, amount)?;

        let config = &mut ctx.accounts.config;
        config.quest_count = config.quest_count.saturating_add(1);

        emit!(QuestCreated {
            quest: quest.key(),
            quest_id,
            creator: quest.creator,
            token_mint: quest.token_mint,
            amount,
            deadline,
            max_winners,
        });
        Ok(())
    }

    pub fn top_up_quest(
        ctx: Context<TopUpQuest>,
        additional_amount: u64,
        additional_winners: u16,
        new_max_winners: u16,
    ) -> Result<()> {
        require!(!ctx.accounts.config.paused, CustomError::ContractPaused);

        let quest = &mut ctx.accounts.quest;
        require!(quest.status()? == QuestStatus::Active, CustomError::QuestNotActive);
        require!(
            ctx.accounts.creator.key() == quest.creator
                || ctx.accounts.creator.key() == ctx.accounts.config.owner,
            CustomError::Unauthorized
        );
        require!(
            additional_amount > 0 || additional_winners > 0,
            CustomError::InvalidTopUp
        );

        if additional_amount > 0 {
            let transfer_ctx = CpiContext::new(
                ctx.accounts.token_program.to_account_info(),
                Transfer {
                    from: ctx.accounts.creator_token_account.to_account_info(),
                    to: ctx.accounts.vault.to_account_info(),
                    authority: ctx.accounts.creator.to_account_info(),
                },
            );
            token::transfer(transfer_ctx, additional_amount)?;
            quest.amount = quest
                .amount
                .checked_add(additional_amount)
                .ok_or(CustomError::ArithmeticOverflow)?;
        }

        if additional_winners > 0 {
            let expected_new_max = quest
                .max_winners
                .checked_add(additional_winners)
                .ok_or(CustomError::ArithmeticOverflow)?;
            require!(new_max_winners == expected_new_max, CustomError::InvalidMaxWinners);
            require!(new_max_winners <= MAX_WINNERS_CAP, CustomError::InvalidMaxWinners);
            quest.max_winners = new_max_winners;
            quest
                .winners
                .resize(new_max_winners as usize, Pubkey::default());
            quest.winner_amounts
                .resize(new_max_winners as usize, 0);
        }

        emit!(QuestToppedUp {
            quest: quest.key(),
            funder: ctx.accounts.creator.key(),
            additional_amount,
            additional_winners,
            new_amount: quest.amount,
            new_max_winners: quest.max_winners,
        });
        Ok(())
    }

    pub fn send_reward(
        ctx: Context<SendReward>,
        main_winner_amount: u64,
        skip_claimed_check: bool,
    ) -> Result<()> {
        require!(!ctx.accounts.config.paused, CustomError::ContractPaused);
        require!(
            ctx.accounts.owner.key() == ctx.accounts.config.owner,
            CustomError::Unauthorized
        );
        require!(main_winner_amount > 0, CustomError::InvalidAmount);

        let winner_key = ctx.accounts.winner.key();
        let quest_key = ctx.accounts.quest.key();
        let token_mint = ctx.accounts.quest.token_mint;
        let config_bump = ctx.accounts.config.bump;

        {
            let quest = &ctx.accounts.quest;
            require!(quest.status()? == QuestStatus::Active, CustomError::QuestNotActive);
            require!(
                quest.winner_count < quest.max_winners,
                CustomError::MaxWinnersReached
            );
            if !skip_claimed_check {
                require!(!quest.has_winner(&winner_key), CustomError::AlreadyRewarded);
            }
            let new_distributed = quest
                .distributed
                .checked_add(main_winner_amount)
                .ok_or(CustomError::ArithmeticOverflow)?;
            require!(
                new_distributed <= quest.amount,
                CustomError::InsufficientRewardBalance
            );
        }

        let winner_token = &ctx.accounts.winner_token_account;
        require!(
            winner_token.mint == token_mint,
            CustomError::MissingAssociatedTokenAccount
        );
        require!(
            winner_token.owner == winner_key,
            CustomError::MissingAssociatedTokenAccount
        );

        transfer_from_vault(
            &ctx.accounts.token_program,
            &ctx.accounts.vault,
            &ctx.accounts.winner_token_account,
            &ctx.accounts.config,
            config_bump,
            main_winner_amount,
        )?;

        let quest = &mut ctx.accounts.quest;
        quest.record_main_winner_payout(winner_key, main_winner_amount, skip_claimed_check)?;
        quest.distributed = quest
            .distributed
            .checked_add(main_winner_amount)
            .ok_or(CustomError::ArithmeticOverflow)?;

        emit!(RewardPaid {
            quest: quest_key,
            winner: winner_key,
            amount: main_winner_amount,
        });
        Ok(())
    }

    pub fn send_referrer_reward(
        ctx: Context<SendReferrerReward>,
        amount: u64,
    ) -> Result<()> {
        require!(!ctx.accounts.config.paused, CustomError::ContractPaused);
        require!(
            ctx.accounts.owner.key() == ctx.accounts.config.owner,
            CustomError::Unauthorized
        );
        require!(amount > 0, CustomError::InvalidAmount);

        let token_mint = ctx.accounts.quest.token_mint;
        let quest_key = ctx.accounts.quest.key();
        let config_bump = ctx.accounts.config.bump;
        let referrer = ctx.accounts.referrer_token_account.owner;

        require!(
            ctx.accounts.referrer_token_account.mint == token_mint,
            CustomError::MissingAssociatedTokenAccount
        );

        let new_distributed = {
            let quest = &ctx.accounts.quest;
            require!(quest.status()? == QuestStatus::Active, CustomError::QuestNotActive);
            let new_distributed = quest
                .distributed
                .checked_add(amount)
                .ok_or(CustomError::ArithmeticOverflow)?;
            require!(
                new_distributed <= quest.amount,
                CustomError::InsufficientRewardBalance
            );
            new_distributed
        };

        transfer_from_vault(
            &ctx.accounts.token_program,
            &ctx.accounts.vault,
            &ctx.accounts.referrer_token_account,
            &ctx.accounts.config,
            config_bump,
            amount,
        )?;

        ctx.accounts.quest.distributed = new_distributed;

        emit!(ReferrerRewardPaid {
            quest: quest_key,
            referrer,
            amount,
        });
        Ok(())
    }

    pub fn update_quest_status(ctx: Context<UpdateQuestStatus>, is_active: bool) -> Result<()> {
        require!(
            ctx.accounts.owner.key() == ctx.accounts.config.owner,
            CustomError::Unauthorized
        );

        let quest = &mut ctx.accounts.quest;
        if is_active {
            require!(
                quest.status()? != QuestStatus::Cancelled,
                CustomError::QuestNotActive
            );
            quest.set_status(QuestStatus::Active);
        } else {
            quest.set_status(QuestStatus::Ended);
        }

        emit!(QuestStatusUpdated {
            quest: quest.key(),
            is_active,
        });
        Ok(())
    }

    pub fn withdraw_excess_tokens(ctx: Context<WithdrawExcessTokens>) -> Result<()> {
        require!(
            ctx.accounts.owner.key() == ctx.accounts.config.owner,
            CustomError::Unauthorized
        );
        require!(!ctx.accounts.config.paused, CustomError::ContractPaused);

        let mint = ctx.accounts.token_mint.key();
        let mut total_escrowed = 0u64;

        for quest_info in ctx.remaining_accounts.iter() {
            let quest = deserialize_quest(quest_info)?;
            if quest.token_mint != mint || quest.status()? != QuestStatus::Active {
                continue;
            }
            total_escrowed = total_escrowed
                .checked_add(quest.remaining_escrow()?)
                .ok_or(CustomError::ArithmeticOverflow)?;
        }

        let vault_balance = ctx.accounts.vault.amount;
        require!(
            vault_balance > total_escrowed,
            CustomError::NoExcessTokens
        );
        let withdrawable = vault_balance
            .checked_sub(total_escrowed)
            .ok_or(CustomError::ArithmeticOverflow)?;

        transfer_from_vault(
            &ctx.accounts.token_program,
            &ctx.accounts.vault,
            &ctx.accounts.owner_token_account,
            &ctx.accounts.config,
            ctx.accounts.config.bump,
            withdrawable,
        )?;

        emit!(ExcessTokensWithdrawn {
            mint,
            amount: withdrawable,
            owner: ctx.accounts.owner.key(),
        });
        Ok(())
    }

    pub fn end_quest(ctx: Context<EndQuest>) -> Result<()> {
        let quest = &mut ctx.accounts.quest;
        require!(quest.status()? == QuestStatus::Active, CustomError::QuestNotActive);
        require!(
            ctx.accounts.authority.key() == quest.creator
                || ctx.accounts.authority.key() == ctx.accounts.config.owner,
            CustomError::Unauthorized
        );
        quest.set_status(QuestStatus::Ended);
        emit!(QuestEnded { quest: quest.key() });
        Ok(())
    }

    pub fn cancel_quest(ctx: Context<CancelQuest>) -> Result<()> {
        require!(!ctx.accounts.config.paused, CustomError::ContractPaused);

        let quest = &mut ctx.accounts.quest;
        require!(quest.status()? == QuestStatus::Active, CustomError::QuestNotActive);
        require!(
            ctx.accounts.authority.key() == quest.creator
                || ctx.accounts.authority.key() == ctx.accounts.config.owner,
            CustomError::Unauthorized
        );

        let refund_amount = quest
            .amount
            .checked_sub(quest.distributed)
            .ok_or(CustomError::ArithmeticOverflow)?;

        quest.set_status(QuestStatus::Cancelled);
        quest.amount = quest.distributed;

        if refund_amount > 0 {
            transfer_from_vault(
                &ctx.accounts.token_program,
                &ctx.accounts.vault,
                &ctx.accounts.creator_token_account,
                &ctx.accounts.config,
                ctx.accounts.config.bump,
                refund_amount,
            )?;
        }

        emit!(QuestCancelled {
            quest: quest.key(),
            refund_amount,
        });
        Ok(())
    }

    pub fn claim_remaining_reward(ctx: Context<ClaimRemainingReward>) -> Result<()> {
        require!(!ctx.accounts.config.paused, CustomError::ContractPaused);

        let quest = &mut ctx.accounts.quest;
        require!(
            quest.status()? == QuestStatus::Ended,
            CustomError::QuestNotActive
        );
        require!(
            ctx.accounts.claimer.key() == quest.creator
                || ctx.accounts.claimer.key() == ctx.accounts.config.owner,
            CustomError::Unauthorized
        );

        let now = Clock::get()?.unix_timestamp;
        let unlock_at = quest
            .deadline
            .checked_add(604_800)
            .ok_or(CustomError::ArithmeticOverflow)?;
        require!(now >= unlock_at, CustomError::WithdrawalTooEarly);

        let remaining_amount = quest
            .amount
            .checked_sub(quest.distributed)
            .ok_or(CustomError::ArithmeticOverflow)?;
        require!(remaining_amount > 0, CustomError::NoTokensToWithdraw);

        quest.amount = quest.distributed;

        transfer_from_vault(
            &ctx.accounts.token_program,
            &ctx.accounts.vault,
            &ctx.accounts.creator_token_account,
            &ctx.accounts.config,
            ctx.accounts.config.bump,
            remaining_amount,
        )?;

        emit!(RemainingRewardClaimed {
            quest: quest.key(),
            creator: quest.creator,
            amount: remaining_amount,
        });
        Ok(())
    }

    pub fn close_quest(ctx: Context<CloseQuest>) -> Result<()> {
        let quest = &ctx.accounts.quest;
        let status = quest.status()?;
        require!(
            status == QuestStatus::Ended || status == QuestStatus::Cancelled,
            CustomError::QuestNotClosable
        );
        require!(
            quest.amount == quest.distributed,
            CustomError::QuestNotSettled
        );
        require!(
            ctx.accounts.creator.key() == quest.creator,
            CustomError::Unauthorized
        );

        emit!(QuestClosed { quest: quest.key() });
        Ok(())
    }

    pub fn pause(ctx: Context<AdminOnly>) -> Result<()> {
        let config = &mut ctx.accounts.config;
        require!(!config.paused, CustomError::AlreadyPaused);
        config.paused = true;
        Ok(())
    }

    pub fn unpause(ctx: Context<AdminOnly>) -> Result<()> {
        let config = &mut ctx.accounts.config;
        require!(config.paused, CustomError::NotPaused);
        config.paused = false;
        Ok(())
    }

    pub fn set_owner(ctx: Context<SetOwner>, new_owner: Pubkey) -> Result<()> {
        require!(new_owner != Pubkey::default(), CustomError::InvalidAddress);
        ctx.accounts.config.owner = new_owner;
        Ok(())
    }
}

fn validate_quest_id(quest_id: &str) -> Result<()> {
    require!(!quest_id.is_empty(), CustomError::InvalidQuestId);
    require!(
        quest_id.len() <= MAX_QUEST_ID_LEN,
        CustomError::InvalidQuestId
    );
    Ok(())
}

fn require_supported_mint(config: &Config, mint: &Pubkey) -> Result<()> {
    require!(
        config.supported_mints.contains(mint),
        CustomError::UnsupportedTokenMint
    );
    Ok(())
}

fn transfer_from_vault<'info>(
    token_program: &Program<'info, Token>,
    vault: &Account<'info, TokenAccount>,
    destination: &Account<'info, TokenAccount>,
    config: &Account<'info, Config>,
    config_bump: u8,
    amount: u64,
) -> Result<()> {
    let signer_seeds: &[&[&[u8]]] = &[&[CONFIG_SEED, &[config_bump]]];
    token::transfer(
        CpiContext::new_with_signer(
            token_program.to_account_info(),
            Transfer {
                from: vault.to_account_info(),
                to: destination.to_account_info(),
                authority: config.to_account_info(),
            },
            signer_seeds,
        ),
        amount,
    )
}

fn deserialize_quest(account_info: &AccountInfo) -> Result<Quest> {
    let data = account_info.try_borrow_data()?;
    let mut bytes: &[u8] = &data;
    Quest::try_deserialize(&mut bytes).map_err(|_| CustomError::InvalidQuestStatus.into())
}

#[event]
pub struct VaultInitialized {
    pub mint: Pubkey,
    pub vault: Pubkey,
}

#[event]
pub struct QuestCreated {
    pub quest: Pubkey,
    pub quest_id: String,
    pub creator: Pubkey,
    pub token_mint: Pubkey,
    pub amount: u64,
    pub deadline: i64,
    pub max_winners: u16,
}

#[event]
pub struct QuestToppedUp {
    pub quest: Pubkey,
    pub funder: Pubkey,
    pub additional_amount: u64,
    pub additional_winners: u16,
    pub new_amount: u64,
    pub new_max_winners: u16,
}

#[event]
pub struct RewardPaid {
    pub quest: Pubkey,
    pub winner: Pubkey,
    pub amount: u64,
}

#[event]
pub struct ReferrerRewardPaid {
    pub quest: Pubkey,
    pub referrer: Pubkey,
    pub amount: u64,
}

#[event]
pub struct QuestStatusUpdated {
    pub quest: Pubkey,
    pub is_active: bool,
}

#[event]
pub struct ExcessTokensWithdrawn {
    pub mint: Pubkey,
    pub amount: u64,
    pub owner: Pubkey,
}

#[event]
pub struct QuestEnded {
    pub quest: Pubkey,
}

#[event]
pub struct QuestCancelled {
    pub quest: Pubkey,
    pub refund_amount: u64,
}

#[event]
pub struct RemainingRewardClaimed {
    pub quest: Pubkey,
    pub creator: Pubkey,
    pub amount: u64,
}

#[event]
pub struct QuestClosed {
    pub quest: Pubkey,
}

#[error_code]
pub enum CustomError {
    #[msg("Contract is paused")]
    ContractPaused,
    #[msg("Unsupported token mint")]
    UnsupportedTokenMint,
    #[msg("Unauthorized")]
    Unauthorized,
    #[msg("Quest is not active")]
    QuestNotActive,
    #[msg("Quest cannot be closed in its current state")]
    QuestNotClosable,
    #[msg("Quest still has unsettled funds")]
    QuestNotSettled,
    #[msg("Invalid quest status")]
    InvalidQuestStatus,
    #[msg("Insufficient reward balance")]
    InsufficientRewardBalance,
    #[msg("Max winners limit reached")]
    MaxWinnersReached,
    #[msg("Winner has already been rewarded")]
    AlreadyRewarded,
    #[msg("No tokens to withdraw")]
    NoTokensToWithdraw,
    #[msg("Must wait 1 week after quest deadline")]
    WithdrawalTooEarly,
    #[msg("Missing associated token account")]
    MissingAssociatedTokenAccount,
    #[msg("Amount must be greater than zero")]
    InvalidAmount,
    #[msg("Deadline must be in the future")]
    InvalidDeadline,
    #[msg("Max winners must be greater than zero and within cap")]
    InvalidMaxWinners,
    #[msg("Quest id is empty or exceeds the maximum allowed length")]
    InvalidQuestId,
    #[msg("Cannot exceed the maximum number of supported mints")]
    MaxSupportedMintsReached,
    #[msg("Mint is already supported")]
    MintAlreadySupported,
    #[msg("Address cannot be the default Pubkey")]
    InvalidAddress,
    #[msg("Arithmetic overflow or underflow")]
    ArithmeticOverflow,
    #[msg("Top up must increase amount or winners")]
    InvalidTopUp,
    #[msg("Contract is already paused")]
    AlreadyPaused,
    #[msg("Contract is not paused")]
    NotPaused,
    #[msg("Too many referrers in one transaction")]
    TooManyReferrers,
    #[msg("Referrer token accounts do not match referrer amounts")]
    InvalidReferrerAccounts,
    #[msg("No excess tokens available to withdraw")]
    NoExcessTokens,
}

#[derive(Accounts)]
pub struct Initialize<'info> {
    #[account(mut)]
    pub owner: Signer<'info>,
    #[account(
        init,
        payer = owner,
        space = Config::SPACE,
        seeds = [CONFIG_SEED],
        bump
    )]
    pub config: Account<'info, Config>,
    pub system_program: Program<'info, System>,
}

#[derive(Accounts)]
pub struct InitVault<'info> {
    #[account(mut)]
    pub owner: Signer<'info>,
    #[account(
        mut,
        seeds = [CONFIG_SEED],
        bump = config.bump,
        constraint = config.owner == owner.key() @ CustomError::Unauthorized
    )]
    pub config: Account<'info, Config>,
    pub token_mint: Account<'info, Mint>,
    #[account(
        init,
        payer = owner,
        seeds = [VAULT_SEED, token_mint.key().as_ref()],
        bump,
        token::mint = token_mint,
        token::authority = config,
    )]
    pub vault: Account<'info, TokenAccount>,
    pub token_program: Program<'info, Token>,
    pub system_program: Program<'info, System>,
    pub rent: Sysvar<'info, Rent>,
}

#[derive(Accounts)]
#[instruction(_quest_id: String, _amount: u64, _deadline: i64, max_winners: u16)]
pub struct CreateQuest<'info> {
    #[account(mut)]
    pub creator: Signer<'info>,
    #[account(
        mut,
        seeds = [CONFIG_SEED],
        bump = config.bump,
    )]
    pub config: Account<'info, Config>,
    pub token_mint: Account<'info, Mint>,
    #[account(
        mut,
        seeds = [VAULT_SEED, token_mint.key().as_ref()],
        bump,
        token::mint = token_mint,
        token::authority = config,
    )]
    pub vault: Account<'info, TokenAccount>,
    #[account(
        mut,
        constraint = creator_token_account.mint == token_mint.key(),
        constraint = creator_token_account.owner == creator.key()
    )]
    pub creator_token_account: Account<'info, TokenAccount>,
    #[account(
        init,
        payer = creator,
        space = Quest::space(max_winners),
        seeds = [QUEST_SEED, _quest_id.as_bytes()],
        bump
    )]
    pub quest: Account<'info, Quest>,
    pub token_program: Program<'info, Token>,
    pub system_program: Program<'info, System>,
}

#[derive(Accounts)]
#[instruction(additional_amount: u64, additional_winners: u16, new_max_winners: u16)]
pub struct TopUpQuest<'info> {
    #[account(mut)]
    pub creator: Signer<'info>,
    #[account(
        seeds = [CONFIG_SEED],
        bump = config.bump,
    )]
    pub config: Account<'info, Config>,
    #[account(
        mut,
        realloc = Quest::space(new_max_winners),
        realloc::payer = creator,
        realloc::zero = false,
    )]
    pub quest: Account<'info, Quest>,
    #[account(
        mut,
        seeds = [VAULT_SEED, quest.token_mint.as_ref()],
        bump,
        token::mint = quest.token_mint,
        token::authority = config,
    )]
    pub vault: Account<'info, TokenAccount>,
    #[account(
        mut,
        constraint = creator_token_account.mint == quest.token_mint,
        constraint = creator_token_account.owner == creator.key()
    )]
    pub creator_token_account: Account<'info, TokenAccount>,
    pub token_program: Program<'info, Token>,
    pub system_program: Program<'info, System>,
}

#[derive(Accounts)]
pub struct SendReward<'info> {
    #[account(mut)]
    pub owner: Signer<'info>,
    #[account(
        seeds = [CONFIG_SEED],
        bump = config.bump,
        constraint = config.owner == owner.key() @ CustomError::Unauthorized
    )]
    pub config: Account<'info, Config>,
    #[account(mut)]
    pub quest: Account<'info, Quest>,
    #[account(
        mut,
        seeds = [VAULT_SEED, quest.token_mint.as_ref()],
        bump,
        token::mint = quest.token_mint,
        token::authority = config,
    )]
    pub vault: Account<'info, TokenAccount>,
    /// CHECK: validated via winner token account ownership
    pub winner: AccountInfo<'info>,
    #[account(
        mut,
        constraint = winner_token_account.mint == quest.token_mint,
        constraint = winner_token_account.owner == winner.key()
    )]
    pub winner_token_account: Account<'info, TokenAccount>,
    pub token_program: Program<'info, Token>,
}

#[derive(Accounts)]
pub struct SendReferrerReward<'info> {
    #[account(mut)]
    pub owner: Signer<'info>,
    #[account(
        seeds = [CONFIG_SEED],
        bump = config.bump,
        constraint = config.owner == owner.key() @ CustomError::Unauthorized
    )]
    pub config: Account<'info, Config>,
    #[account(mut)]
    pub quest: Account<'info, Quest>,
    #[account(
        mut,
        seeds = [VAULT_SEED, quest.token_mint.as_ref()],
        bump,
        token::mint = quest.token_mint,
        token::authority = config,
    )]
    pub vault: Account<'info, TokenAccount>,
    #[account(mut)]
    pub referrer_token_account: Account<'info, TokenAccount>,
    pub token_program: Program<'info, Token>,
}

#[derive(Accounts)]
pub struct UpdateQuestStatus<'info> {
    #[account(mut)]
    pub owner: Signer<'info>,
    #[account(
        seeds = [CONFIG_SEED],
        bump = config.bump,
        constraint = config.owner == owner.key() @ CustomError::Unauthorized
    )]
    pub config: Account<'info, Config>,
    #[account(mut)]
    pub quest: Account<'info, Quest>,
}

#[derive(Accounts)]
pub struct WithdrawExcessTokens<'info> {
    #[account(mut)]
    pub owner: Signer<'info>,
    #[account(
        seeds = [CONFIG_SEED],
        bump = config.bump,
        constraint = config.owner == owner.key() @ CustomError::Unauthorized
    )]
    pub config: Account<'info, Config>,
    pub token_mint: Account<'info, Mint>,
    #[account(
        mut,
        seeds = [VAULT_SEED, token_mint.key().as_ref()],
        bump,
        token::mint = token_mint,
        token::authority = config,
    )]
    pub vault: Account<'info, TokenAccount>,
    #[account(
        mut,
        constraint = owner_token_account.mint == token_mint.key(),
        constraint = owner_token_account.owner == owner.key()
    )]
    pub owner_token_account: Account<'info, TokenAccount>,
    pub token_program: Program<'info, Token>,
}

#[derive(Accounts)]
pub struct EndQuest<'info> {
    pub authority: Signer<'info>,
    #[account(
        seeds = [CONFIG_SEED],
        bump = config.bump,
    )]
    pub config: Account<'info, Config>,
    #[account(mut)]
    pub quest: Account<'info, Quest>,
}

#[derive(Accounts)]
pub struct CancelQuest<'info> {
    pub authority: Signer<'info>,
    #[account(
        seeds = [CONFIG_SEED],
        bump = config.bump,
    )]
    pub config: Account<'info, Config>,
    #[account(mut)]
    pub quest: Account<'info, Quest>,
    #[account(
        mut,
        seeds = [VAULT_SEED, quest.token_mint.as_ref()],
        bump,
        token::mint = quest.token_mint,
        token::authority = config,
    )]
    pub vault: Account<'info, TokenAccount>,
    #[account(
        mut,
        constraint = creator_token_account.mint == quest.token_mint,
        constraint = creator_token_account.owner == quest.creator
    )]
    pub creator_token_account: Account<'info, TokenAccount>,
    pub token_program: Program<'info, Token>,
}

#[derive(Accounts)]
pub struct ClaimRemainingReward<'info> {
    pub claimer: Signer<'info>,
    #[account(
        seeds = [CONFIG_SEED],
        bump = config.bump,
    )]
    pub config: Account<'info, Config>,
    #[account(mut)]
    pub quest: Account<'info, Quest>,
    #[account(
        mut,
        seeds = [VAULT_SEED, quest.token_mint.as_ref()],
        bump,
        token::mint = quest.token_mint,
        token::authority = config,
    )]
    pub vault: Account<'info, TokenAccount>,
    #[account(
        mut,
        constraint = creator_token_account.mint == quest.token_mint,
        constraint = creator_token_account.owner == quest.creator
    )]
    pub creator_token_account: Account<'info, TokenAccount>,
    pub token_program: Program<'info, Token>,
}

#[derive(Accounts)]
pub struct CloseQuest<'info> {
    #[account(mut)]
    pub creator: Signer<'info>,
    #[account(
        mut,
        close = creator,
        constraint = quest.creator == creator.key() @ CustomError::Unauthorized
    )]
    pub quest: Account<'info, Quest>,
}

#[derive(Accounts)]
pub struct AdminOnly<'info> {
    #[account(mut)]
    pub owner: Signer<'info>,
    #[account(
        mut,
        seeds = [CONFIG_SEED],
        bump = config.bump,
        constraint = config.owner == owner.key() @ CustomError::Unauthorized
    )]
    pub config: Account<'info, Config>,
}

#[derive(Accounts)]
pub struct SetOwner<'info> {
    #[account(mut)]
    pub current_owner: Signer<'info>,
    #[account(
        mut,
        seeds = [CONFIG_SEED],
        bump = config.bump,
        constraint = config.owner == current_owner.key() @ CustomError::Unauthorized
    )]
    pub config: Account<'info, Config>,
}
