use anchor_lang::{
    prelude::*,
    solana_program::program::{invoke, invoke_signed},
};
use anchor_spl::{
    associated_token::AssociatedToken,
    token::{self, Mint, Token, TokenAccount, Transfer},
};
use mpl_core::accounts::BaseAssetV1;

declare_id!("Fg6PaFpoGXkYsidMpWTK6W2BeZ7FEfcYkg476zPFsLnS");

/// Official Circle devnet USDC mint used by the hackathon.
pub const DEVNET_USDC_MINT: Pubkey = pubkey!("4zMMC9srt5Ri5X14GAgXhaHii3GnPAEERYPJgZJDncDU");

const FEE_NUMERATOR: u64 = 5;
const FEE_DENOMINATOR: u64 = 1_000;

#[program]
pub mod kataster_chain {
    use super::*;

    pub fn initialize(ctx: Context<Initialize>, authority: Pubkey) -> Result<()> {
        let treasury = &mut ctx.accounts.treasury;
        treasury.authority = authority;
        treasury.total_collected = 0;
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    pub fn list_property(
        ctx: Context<ListProperty>,
        plot_id: String,
        municipality: String,
        land_type: u8,
        area_m2: u64,
        price_usdc: u64,
    ) -> Result<()> {
        require!(price_usdc > 0, KatasterError::InvalidAmount);
        require!(plot_id.len() <= ListingAccount::PLOT_LEN, KatasterError::PlotIdTooLong);
        require!(
            municipality.len() <= ListingAccount::MUNIC_LEN,
            KatasterError::MunicipalityTooLong
        );

        let asset_key = ctx.accounts.asset.key();

        require_keys_eq!(
            ctx.accounts.asset.owner,
            ctx.accounts.seller.key(),
            KatasterError::NotAssetOwner
        );

        invoke_mpl_core_transfer(
            &ctx.accounts.mpl_core_program.to_account_info(),
            &ctx.accounts.asset.to_account_info(),
            &ctx.accounts.seller.to_account_info(),
            Some(&ctx.accounts.seller.to_account_info()),
            &ctx.accounts.listing.to_account_info(),
            &ctx.accounts.system_program.to_account_info(),
            None,
            &[],
        )?;

        let listing = &mut ctx.accounts.listing;
        listing.listed_by = ctx.accounts.seller.key();
        listing.owner = ctx.accounts.seller.key();
        listing.nft_asset = asset_key;
        listing.price_usdc = price_usdc;
        listing.plot_id = plot_id.clone();
        listing.municipality = municipality.clone();
        listing.land_type = land_type;
        listing.area_m2 = area_m2;
        listing.is_active = true;
        listing.created_at = Clock::get()?.unix_timestamp;
        listing.sold_at = 0;
        listing.bump = ctx.bumps.listing;

        emit!(ListingCreated {
            seller: ctx.accounts.seller.key(),
            nft_asset: asset_key,
            price_usdc,
            plot_id,
            municipality,
            land_type,
            area_m2,
        });

        Ok(())
    }

    pub fn buy_property(ctx: Context<BuyProperty>) -> Result<()> {
        let listing_key = ctx.accounts.listing.key();
        let listing = &mut ctx.accounts.listing;

        require!(listing.is_active, KatasterError::InactiveListing);
        require_keys_eq!(
            ctx.accounts.asset.key(),
            listing.nft_asset,
            KatasterError::AssetMismatch
        );
        require_keys_eq!(
            ctx.accounts.asset.owner,
            listing_key,
            KatasterError::EscrowMismatch
        );

        let seller_pk = listing.owner;
        require_keys_eq!(seller_pk, ctx.accounts.seller.key(), KatasterError::SellerMismatch);

        let price = listing.price_usdc;
        let fee = calculate_fee(price)?;
        let total = price
            .checked_add(fee)
            .ok_or(error!(KatasterError::MathOverflow))?;

        require!(
            ctx.accounts.buyer_usdc.amount >= total,
            KatasterError::InsufficientUsdc
        );

        let cpi_buyer_signer = ctx.accounts.buyer.to_account_info();

        let cpi_to_seller = CpiContext::new(
            ctx.accounts.token_program.to_account_info(),
            Transfer {
                from: ctx.accounts.buyer_usdc.to_account_info(),
                to: ctx.accounts.seller_usdc.to_account_info(),
                authority: cpi_buyer_signer.clone(),
            },
        );
        token::transfer(cpi_to_seller, price)?;

        let cpi_to_treasury = CpiContext::new(
            ctx.accounts.token_program.to_account_info(),
            Transfer {
                from: ctx.accounts.buyer_usdc.to_account_info(),
                to: ctx.accounts.treasury_usdc.to_account_info(),
                authority: cpi_buyer_signer,
            },
        );
        token::transfer(cpi_to_treasury, fee)?;

        let bump = &[listing.bump];
        let asset_key = listing.nft_asset;
        let seeds: &[&[u8]] = &[ListingAccount::PREFIX, asset_key.as_ref(), bump];
        invoke_mpl_core_transfer(
            &ctx.accounts.mpl_core_program.to_account_info(),
            &ctx.accounts.asset.to_account_info(),
            &ctx.accounts.buyer.to_account_info(),
            Some(&listing.to_account_info()),
            &ctx.accounts.buyer.to_account_info(),
            &ctx.accounts.system_program.to_account_info(),
            None,
            &[seeds],
        )?;

        let ts = Clock::get()?.unix_timestamp;
        listing.owner = ctx.accounts.buyer.key();
        listing.is_active = false;
        listing.sold_at = ts;

        ctx.accounts.treasury_state.total_collected = ctx
            .accounts
            .treasury_state
            .total_collected
            .checked_add(fee)
            .ok_or(error!(KatasterError::MathOverflow))?;

        emit!(PropertySold {
            buyer: ctx.accounts.buyer.key(),
            seller: seller_pk,
            nft_asset: asset_key,
            price_usdc: price,
            fee_usdc: fee,
            ts,
        });

        Ok(())
    }

    pub fn cancel_listing(ctx: Context<CancelListing>) -> Result<()> {
        let listing_key = ctx.accounts.listing.key();
        let listing = &mut ctx.accounts.listing;
        require!(listing.is_active, KatasterError::InactiveListing);
        require_keys_eq!(
            listing.listed_by,
            ctx.accounts.listed_by.key(),
            KatasterError::UnauthorizedCancel
        );
        require_keys_eq!(
            ctx.accounts.asset.key(),
            listing.nft_asset,
            KatasterError::AssetMismatch
        );
        require_keys_eq!(
            ctx.accounts.asset.owner,
            listing_key,
            KatasterError::EscrowMismatch
        );

        let bump = &[listing.bump];
        let asset_key = listing.nft_asset;
        let seeds: &[&[u8]] = &[ListingAccount::PREFIX, asset_key.as_ref(), bump];

        invoke_mpl_core_transfer(
            &ctx.accounts.mpl_core_program.to_account_info(),
            &ctx.accounts.asset.to_account_info(),
            &ctx.accounts.listed_by.to_account_info(),
            Some(&listing.to_account_info()),
            &ctx.accounts.listed_by.to_account_info(),
            &ctx.accounts.system_program.to_account_info(),
            None,
            &[seeds],
        )?;

        Ok(())
    }
}

#[derive(Accounts)]
pub struct Initialize<'info> {
    #[account(mut)]
    pub payer: Signer<'info>,
    #[account(
        init,
        payer = payer,
        seeds = [TreasuryAccount::PREFIX],
        bump,
        space = 8 + TreasuryAccount::INIT_SPACE
    )]
    pub treasury: Account<'info, TreasuryAccount>,
    pub system_program: Program<'info, System>,
}

#[derive(Accounts)]
#[instruction(plot_id: String, municipality: String, land_type: u8, area_m2: u64, price_usdc: u64)]
pub struct ListProperty<'info> {
    #[account(mut)]
    pub seller: Signer<'info>,
    /// CHECK: constrained to Metaplex Core program id
    #[account(address = mpl_core::ID)]
    pub mpl_core_program: UncheckedAccount<'info>,
    #[account(mut, owner = mpl_core::ID)]
    pub asset: Box<Account<'info, BaseAssetV1>>,
    pub system_program: Program<'info, System>,
    #[account(
        init,
        payer = seller,
        space = 8 + ListingAccount::INIT_SPACE,
        seeds = [ListingAccount::PREFIX, asset.key().as_ref()],
        bump
    )]
    pub listing: Account<'info, ListingAccount>,
}

#[derive(Accounts)]
pub struct BuyProperty<'info> {
    #[account(mut)]
    pub buyer: Signer<'info>,
    /// CHECK: constrained to Metaplex Core program id
    #[account(address = mpl_core::ID)]
    pub mpl_core_program: UncheckedAccount<'info>,
    /// CHECK: seller wallet receiving USDC
    #[account(mut)]
    pub seller: UncheckedAccount<'info>,
    #[account(
        mut,
        seeds = [ListingAccount::PREFIX, asset.key().as_ref()],
        bump = listing.bump,
        constraint = listing.is_active
    )]
    pub listing: Account<'info, ListingAccount>,
    #[account(mut, owner = mpl_core::ID)]
    pub asset: Box<Account<'info, BaseAssetV1>>,
    pub system_program: Program<'info, System>,
    #[account(mut, seeds = [TreasuryAccount::PREFIX], bump)]
    pub treasury_state: Account<'info, TreasuryAccount>,
    #[account(address = DEVNET_USDC_MINT)]
    pub usdc_mint: Box<Account<'info, Mint>>,
    #[account(
        mut,
        associated_token::mint = usdc_mint,
        associated_token::authority = buyer,
    )]
    pub buyer_usdc: Box<Account<'info, TokenAccount>>,
    #[account(
        mut,
        associated_token::mint = usdc_mint,
        associated_token::authority = seller,
    )]
    pub seller_usdc: Box<Account<'info, TokenAccount>>,
    #[account(
        init_if_needed,
        payer = buyer,
        associated_token::mint = usdc_mint,
        associated_token::authority = treasury_state,
    )]
    pub treasury_usdc: Box<Account<'info, TokenAccount>>,
    pub token_program: Program<'info, Token>,
    pub associated_token_program: Program<'info, AssociatedToken>,
}

#[derive(Accounts)]
pub struct CancelListing<'info> {
    #[account(mut)]
    pub listed_by: Signer<'info>,
    /// CHECK: constrained to Metaplex Core program id
    #[account(address = mpl_core::ID)]
    pub mpl_core_program: UncheckedAccount<'info>,
    #[account(mut, owner = mpl_core::ID)]
    pub asset: Box<Account<'info, BaseAssetV1>>,
    pub system_program: Program<'info, System>,
    #[account(
        mut,
        close = listed_by,
        seeds = [ListingAccount::PREFIX, asset.key().as_ref()],
        bump = listing.bump,
        constraint = listing.is_active
    )]
    pub listing: Account<'info, ListingAccount>,
}

#[account]
#[derive(InitSpace)]
pub struct ListingAccount {
    pub listed_by: Pubkey,
    pub owner: Pubkey,
    pub nft_asset: Pubkey,
    pub price_usdc: u64,
    #[max_len(32)]
    pub plot_id: String,
    #[max_len(56)]
    pub municipality: String,
    pub land_type: u8,
    pub area_m2: u64,
    pub is_active: bool,
    pub created_at: i64,
    pub sold_at: i64,
    pub bump: u8,
}

impl ListingAccount {
    pub const PREFIX: &'static [u8] = b"listing_v1";
    pub const PLOT_LEN: usize = 32;
    pub const MUNIC_LEN: usize = 56;
}

#[account]
#[derive(InitSpace)]
pub struct TreasuryAccount {
    pub authority: Pubkey,
    pub total_collected: u64,
}

impl TreasuryAccount {
    pub const PREFIX: &'static [u8] = b"treasury";
}

#[event]
pub struct ListingCreated {
    pub seller: Pubkey,
    pub nft_asset: Pubkey,
    pub price_usdc: u64,
    pub plot_id: String,
    pub municipality: String,
    pub land_type: u8,
    pub area_m2: u64,
}

#[event]
pub struct PropertySold {
    pub buyer: Pubkey,
    pub seller: Pubkey,
    pub nft_asset: Pubkey,
    pub price_usdc: u64,
    pub fee_usdc: u64,
    pub ts: i64,
}

#[error_code]
pub enum KatasterError {
    #[msg("Plot id exceeds maximum length.")]
    PlotIdTooLong,
    #[msg("Municipality exceeds maximum length.")]
    MunicipalityTooLong,
    #[msg("Invalid pricing amount.")]
    InvalidAmount,
    #[msg("Only the NFT owner may list.")]
    NotAssetOwner,
    #[msg("Escrow NFT owner does not match the listing vault.")]
    EscrowMismatch,
    #[msg("Listing is inactive.")]
    InactiveListing,
    #[msg("Seller wallet does not match listing owner.")]
    SellerMismatch,
    #[msg("Only the listing creator may cancel.")]
    UnauthorizedCancel,
    #[msg("Mathematic overflow occurred.")]
    MathOverflow,
    #[msg("Arithmetic failed while computing protocol fee.")]
    FeeMath,
    #[msg("Buyer wallet does not have enough USDC for price + fees.")]
    InsufficientUsdc,
    #[msg("Listing asset pubkey mismatch.")]
    AssetMismatch,
}

fn calculate_fee(price: u64) -> Result<u64> {
    price
        .checked_mul(FEE_NUMERATOR)
        .ok_or(error!(KatasterError::FeeMath))?
        .checked_div(FEE_DENOMINATOR)
        .ok_or(error!(KatasterError::FeeMath).into())
}

/// Executes Metaplex Core `transfer_v1` with CPI account ordering enforced by mpl-core codegen.
///
/// Note: MVP targets standalone Core assets **without** a collection. Supporting collection assets
/// requires passing the optional collection accounts expected by mpl-core.
fn invoke_mpl_core_transfer<'info>(
    mpl_core_program: &AccountInfo<'info>,
    asset: &AccountInfo<'info>,
    payer: &AccountInfo<'info>,
    authority: Option<&AccountInfo<'info>>,
    new_owner: &AccountInfo<'info>,
    system_program: &AccountInfo<'info>,
    compression_proof: Option<mpl_core::types::CompressionProof>,
    signer_seeds: &[&[&[u8]]],
) -> Result<()> {
    let transfer_accounts = mpl_core::instructions::TransferV1 {
        asset: *asset.key,
        collection: None,
        payer: *payer.key,
        authority: authority.map(|a| *a.key),
        new_owner: *new_owner.key,
        system_program: Some(*system_program.key),
        log_wrapper: None,
    };

    let ix = transfer_accounts.instruction(mpl_core::instructions::TransferV1InstructionArgs {
        compression_proof,
    });

    let authority_info = match authority {
        Some(a) => a.to_account_info(),
        None => mpl_core_program.to_account_info(),
    };

    let account_infos = vec![
        asset.to_account_info(),
        mpl_core_program.to_account_info(),
        payer.to_account_info(),
        authority_info,
        new_owner.to_account_info(),
        system_program.to_account_info(),
        mpl_core_program.to_account_info(),
    ];

    if signer_seeds.is_empty() {
        invoke(&ix, &account_infos)?;
    } else {
        invoke_signed(&ix, &account_infos, signer_seeds)?;
    }

    Ok(())
}
