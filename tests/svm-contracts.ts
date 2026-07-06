import * as anchor from "@coral-xyz/anchor";
import { Program } from "@coral-xyz/anchor";
import {
  createAssociatedTokenAccountInstruction,
  createMint,
  getAccount,
  getAssociatedTokenAddress,
  mintTo,
  TOKEN_PROGRAM_ID,
} from "@solana/spl-token";
import {
  Keypair,
  PublicKey,
  SystemProgram,
  Transaction,
} from "@solana/web3.js";
import { expect } from "chai";
import { SvmContracts } from "../target/types/svm_contracts";

describe("svm-contracts v2", () => {
  const provider = anchor.AnchorProvider.env();
  anchor.setProvider(provider);

  const program = anchor.workspace.svmContracts as Program<SvmContracts>;
  const owner = Keypair.generate();
  const creator = Keypair.generate();
  const winner = Keypair.generate();

  let configPda: PublicKey;
  let tokenMint: PublicKey;
  let vaultPda: PublicKey;
  let questPda: PublicKey;
  const questId = "quest-v2-test-001";

  const fund = async (kp: Keypair, sol = 5) => {
    const sig = await provider.connection.requestAirdrop(
      kp.publicKey,
      sol * anchor.web3.LAMPORTS_PER_SOL
    );
    await provider.connection.confirmTransaction(sig);
  };

  const ensureAta = async (
    payer: Keypair,
    ownerPk: PublicKey,
    mint: PublicKey
  ) => {
    const ata = await getAssociatedTokenAddress(mint, ownerPk);
    try {
      await getAccount(provider.connection, ata);
    } catch {
      const tx = new Transaction().add(
        createAssociatedTokenAccountInstruction(
          payer.publicKey,
          ata,
          ownerPk,
          mint
        )
      );
      await provider.sendAndConfirm(tx, [payer]);
    }
    return ata;
  };

  before(async () => {
    await fund(owner);
    await fund(creator);
    await fund(winner);

    [configPda] = PublicKey.findProgramAddressSync(
      [Buffer.from("config")],
      program.programId
    );

    const mintKp = Keypair.generate();
    tokenMint = await createMint(
      provider.connection,
      owner,
      owner.publicKey,
      null,
      6,
      mintKp
    );

    [vaultPda] = PublicKey.findProgramAddressSync(
      [Buffer.from("vault"), tokenMint.toBuffer()],
      program.programId
    );

    [questPda] = PublicKey.findProgramAddressSync(
      [Buffer.from("quest"), Buffer.from(questId)],
      program.programId
    );
  });

  it("initializes config", async () => {
    try {
      await program.account.config.fetch(configPda);
      return;
    } catch {
      await program.methods
        .initialize()
        .accounts({
          owner: owner.publicKey,
          config: configPda,
          systemProgram: SystemProgram.programId,
        })
        .signers([owner])
        .rpc();
    }

    const config = await program.account.config.fetch(configPda);
    expect(config.owner.toString()).to.equal(owner.publicKey.toString());
    expect(config.paused).to.be.false;
  });

  it("initializes vault for mint", async () => {
    try {
      await getAccount(provider.connection, vaultPda);
    } catch {
      await program.methods
        .initVault()
        .accounts({
          owner: owner.publicKey,
          config: configPda,
          tokenMint,
          vault: vaultPda,
          tokenProgram: TOKEN_PROGRAM_ID,
          systemProgram: SystemProgram.programId,
          rent: anchor.web3.SYSVAR_RENT_PUBKEY,
        })
        .signers([owner])
        .rpc();
    }

    const config = await program.account.config.fetch(configPda);
    expect(config.supportedMints.map((m) => m.toString())).to.include(
      tokenMint.toString()
    );
  });

  it("creates quest and deposits into shared vault", async () => {
    const creatorAta = await ensureAta(creator, creator.publicKey, tokenMint);
    await mintTo(
      provider.connection,
      owner,
      tokenMint,
      creatorAta,
      owner,
      1_000_000
    );

    const amount = new anchor.BN(500_000);
    const deadline = new anchor.BN(Math.floor(Date.now() / 1000) + 86400);
    const maxWinners = 10;

    await program.methods
      .createQuest(questId, amount, deadline, maxWinners)
      .accounts({
        creator: creator.publicKey,
        config: configPda,
        tokenMint,
        vault: vaultPda,
        creatorTokenAccount: creatorAta,
        quest: questPda,
        tokenProgram: TOKEN_PROGRAM_ID,
        systemProgram: SystemProgram.programId,
      })
      .signers([creator])
      .rpc();

    const quest = await program.account.quest.fetch(questPda);
    expect(quest.amount.toNumber()).to.equal(500_000);
    expect(quest.maxWinners).to.equal(10);
    expect(quest.winnerCount).to.equal(0);
    expect(quest.status).to.equal(0);

    const vault = await getAccount(provider.connection, vaultPda);
    expect(Number(vault.amount)).to.equal(500_000);
  });

  it("sends reward without creating extra PDAs", async () => {
    const winnerAta = await ensureAta(winner, winner.publicKey, tokenMint);
    const rewardAmount = new anchor.BN(100_000);

    await program.methods
      .sendReward(rewardAmount, false)
      .accounts({
        owner: owner.publicKey,
        config: configPda,
        quest: questPda,
        vault: vaultPda,
        winner: winner.publicKey,
        winnerTokenAccount: winnerAta,
        tokenProgram: TOKEN_PROGRAM_ID,
      })
      .signers([owner])
      .rpc();

    const quest = await program.account.quest.fetch(questPda);
    expect(quest.distributed.toNumber()).to.equal(100_000);
    expect(quest.winnerCount).to.equal(1);
    expect(quest.winners[0].toString()).to.equal(winner.publicKey.toString());

    const balance = await getAccount(provider.connection, winnerAta);
    expect(Number(balance.amount)).to.equal(100_000);
  });

  it("rejects duplicate reward for same winner", async () => {
    const winnerAta = await getAssociatedTokenAddress(
      tokenMint,
      winner.publicKey
    );

    try {
      await program.methods
        .sendReward(new anchor.BN(1), false)
        .accounts({
          owner: owner.publicKey,
          config: configPda,
          quest: questPda,
          vault: vaultPda,
          winner: winner.publicKey,
          winnerTokenAccount: winnerAta,
          tokenProgram: TOKEN_PROGRAM_ID,
        })
        .signers([owner])
        .rpc();
      expect.fail("expected duplicate reward to fail");
    } catch (e) {
      expect(String(e)).to.match(/AlreadyRewarded|already been rewarded/i);
    }
  });

  it("tops up quest amount and winner slots", async () => {
    const creatorAta = await getAssociatedTokenAddress(
      tokenMint,
      creator.publicKey
    );
    await mintTo(
      provider.connection,
      owner,
      tokenMint,
      creatorAta,
      owner,
      200_000
    );

    await program.methods
      .topUpQuest(new anchor.BN(200_000), 5, 15)
      .accounts({
        creator: creator.publicKey,
        config: configPda,
        quest: questPda,
        vault: vaultPda,
        creatorTokenAccount: creatorAta,
        tokenProgram: TOKEN_PROGRAM_ID,
        systemProgram: SystemProgram.programId,
      })
      .signers([creator])
      .rpc();

    const quest = await program.account.quest.fetch(questPda);
    expect(quest.amount.toNumber()).to.equal(700_000);
    expect(quest.maxWinners).to.equal(15);
  });

  it("cancels a separate active quest with partial refund bookkeeping", async () => {
    const cancelQuestId = "quest-cancel-test";
    const [cancelQuestPda] = PublicKey.findProgramAddressSync(
      [Buffer.from("quest"), Buffer.from(cancelQuestId)],
      program.programId
    );

    const creatorAta = await getAssociatedTokenAddress(
      tokenMint,
      creator.publicKey
    );
    const amount = new anchor.BN(300_000);
    const deadline = new anchor.BN(Math.floor(Date.now() / 1000) + 86400);

    await program.methods
      .createQuest(cancelQuestId, amount, deadline, 5)
      .accounts({
        creator: creator.publicKey,
        config: configPda,
        tokenMint,
        vault: vaultPda,
        creatorTokenAccount: creatorAta,
        quest: cancelQuestPda,
        tokenProgram: TOKEN_PROGRAM_ID,
        systemProgram: SystemProgram.programId,
      })
      .signers([creator])
      .rpc();

    const before = await getAccount(provider.connection, creatorAta);

    await program.methods
      .cancelQuest()
      .accounts({
        authority: creator.publicKey,
        config: configPda,
        quest: cancelQuestPda,
        vault: vaultPda,
        creatorTokenAccount: creatorAta,
        tokenProgram: TOKEN_PROGRAM_ID,
      })
      .signers([creator])
      .rpc();

    const quest = await program.account.quest.fetch(cancelQuestPda);
    expect(quest.status).to.equal(2);
    expect(quest.amount.toNumber()).to.equal(quest.distributed.toNumber());

    const after = await getAccount(provider.connection, creatorAta);
    expect(Number(after.amount) - Number(before.amount)).to.equal(300_000);
  });

  it("ends quest and closes a settled cancelled quest", async () => {
    await program.methods
      .endQuest()
      .accounts({
        authority: owner.publicKey,
        config: configPda,
        quest: questPda,
      })
      .signers([owner])
      .rpc();

    const ended = await program.account.quest.fetch(questPda);
    expect(ended.status).to.equal(1);

    const cancelQuestId = "quest-close-test";
    const [closeQuestPda] = PublicKey.findProgramAddressSync(
      [Buffer.from("quest"), Buffer.from(cancelQuestId)],
      program.programId
    );
    const creatorAta = await getAssociatedTokenAddress(
      tokenMint,
      creator.publicKey
    );
    const amount = new anchor.BN(120_000);
    const deadline = new anchor.BN(Math.floor(Date.now() / 1000) + 86400);

    await program.methods
      .createQuest(cancelQuestId, amount, deadline, 3)
      .accounts({
        creator: creator.publicKey,
        config: configPda,
        tokenMint,
        vault: vaultPda,
        creatorTokenAccount: creatorAta,
        quest: closeQuestPda,
        tokenProgram: TOKEN_PROGRAM_ID,
        systemProgram: SystemProgram.programId,
      })
      .signers([creator])
      .rpc();

    await program.methods
      .cancelQuest()
      .accounts({
        authority: creator.publicKey,
        config: configPda,
        quest: closeQuestPda,
        vault: vaultPda,
        creatorTokenAccount: creatorAta,
        tokenProgram: TOKEN_PROGRAM_ID,
      })
      .signers([creator])
      .rpc();

    const settled = await program.account.quest.fetch(closeQuestPda);
    expect(settled.amount.toNumber()).to.equal(settled.distributed.toNumber());

    const creatorBalanceBeforeClose = await provider.connection.getBalance(
      creator.publicKey
    );

    await program.methods
      .closeQuest()
      .accounts({
        creator: creator.publicKey,
        quest: closeQuestPda,
      })
      .signers([creator])
      .rpc();

    const creatorBalanceAfterClose = await provider.connection.getBalance(
      creator.publicKey
    );
    expect(creatorBalanceAfterClose).to.be.greaterThan(creatorBalanceBeforeClose);
  });
});
