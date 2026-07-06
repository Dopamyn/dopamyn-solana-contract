import * as anchor from "@coral-xyz/anchor";
import { Program } from "@coral-xyz/anchor";
import { Keypair, PublicKey, SystemProgram } from "@solana/web3.js";
import { TOKEN_PROGRAM_ID } from "@solana/spl-token";
import bs58 from "bs58";
import * as fs from "fs";
import * as path from "path";
import { SvmContracts } from "../target/types/svm_contracts";

/** Mainnet USDC (SPL) */
const MAINNET_USDC = new PublicKey(
  "EPjFWdd5AufqSSqeM2qN1xzybapC8G4wEGGkZwyTDt1v"
);

function loadOwnerKeypair(): Keypair {
  const ownerSecret = process.env.SOL_OWNER_PRIVATE_KEY?.trim();
  if (ownerSecret) {
    return Keypair.fromSecretKey(bs58.decode(ownerSecret));
  }

  const keypairPath = path.resolve(
    process.env.DEPLOY_KEYPAIR_PATH || "./deploy-keypair.json"
  );
  if (fs.existsSync(keypairPath)) {
    const secret = Uint8Array.from(
      JSON.parse(fs.readFileSync(keypairPath, "utf8")) as number[]
    );
    return Keypair.fromSecretKey(secret);
  }

  throw new Error(
    "Set SOL_OWNER_PRIVATE_KEY or place ./deploy-keypair.json before running init-mainnet"
  );
}

async function main() {
  const rpcUrl =
    process.env.SOLANA_MAINNET_RPC_URL ||
    process.env.SOLANA_RPC_URL ||
    "https://api.mainnet-beta.solana.com";

  const ownerKeypair = loadOwnerKeypair();
  const connection = new anchor.web3.Connection(rpcUrl, "confirmed");
  const wallet = new anchor.Wallet(ownerKeypair);
  const provider = new anchor.AnchorProvider(connection, wallet, {
    commitment: "confirmed",
  });
  anchor.setProvider(provider);

  const program = anchor.workspace.svmContracts as Program<SvmContracts>;
  const owner = wallet;

  const [configPda] = PublicKey.findProgramAddressSync(
    [Buffer.from("config")],
    program.programId
  );
  const [vaultPda] = PublicKey.findProgramAddressSync(
    [Buffer.from("vault"), MAINNET_USDC.toBuffer()],
    program.programId
  );

  try {
    await program.account.config.fetch(configPda);
    console.log("Config already initialized:", configPda.toBase58());
  } catch {
    const sig = await program.methods
      .initialize()
      .accountsPartial({
        owner: owner.publicKey,
        config: configPda,
        systemProgram: SystemProgram.programId,
      })
      .rpc({ skipPreflight: true });
    console.log("initialize tx:", sig);
  }

  const config = await program.account.config.fetch(configPda);
  const supported = config.supportedMints.map((m) => m.toString());
  if (!supported.includes(MAINNET_USDC.toString())) {
    const sig = await program.methods
      .initVault()
      .accountsPartial({
        owner: owner.publicKey,
        config: configPda,
        tokenMint: MAINNET_USDC,
        vault: vaultPda,
        tokenProgram: TOKEN_PROGRAM_ID,
        systemProgram: SystemProgram.programId,
        rent: anchor.web3.SYSVAR_RENT_PUBKEY,
      })
      .rpc({ skipPreflight: true });
    console.log("init_vault tx:", sig);
  } else {
    console.log("Mainnet USDC vault already supported");
  }

  console.log("Cluster: mainnet");
  console.log("RPC:", rpcUrl);
  console.log("Program:", program.programId.toBase58());
  console.log("Config:", configPda.toBase58());
  console.log("USDC vault:", vaultPda.toBase58());
  console.log("Owner:", owner.publicKey.toBase58());
}

main().catch((err) => {
  console.error(err);
  process.exit(1);
});
