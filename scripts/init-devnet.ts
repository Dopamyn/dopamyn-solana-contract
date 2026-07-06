import * as anchor from "@coral-xyz/anchor";
import { Program } from "@coral-xyz/anchor";
import { Keypair, PublicKey, SystemProgram } from "@solana/web3.js";
import { TOKEN_PROGRAM_ID } from "@solana/spl-token";
import bs58 from "bs58";
import { SvmContracts } from "../target/types/svm_contracts";

const DEVNET_USDC = new PublicKey(
  "4zMMC9srt5Ri5X14GAgXhaHii3GnPAEERYPJgZJDncDU"
);

async function main() {
  const rpcUrl =
    process.env.SOLANA_DEVNET_RPC_URL || "https://api.devnet.solana.com";
  const ownerSecret = process.env.SOL_OWNER_PRIVATE_KEY;
  if (!ownerSecret) {
    throw new Error("Set SOL_OWNER_PRIVATE_KEY before running init-devnet");
  }

  const ownerKeypair = Keypair.fromSecretKey(bs58.decode(ownerSecret));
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
    [Buffer.from("vault"), DEVNET_USDC.toBuffer()],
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
  if (!supported.includes(DEVNET_USDC.toString())) {
    const sig = await program.methods
      .initVault()
      .accountsPartial({
        owner: owner.publicKey,
        config: configPda,
        tokenMint: DEVNET_USDC,
        vault: vaultPda,
        tokenProgram: TOKEN_PROGRAM_ID,
        systemProgram: SystemProgram.programId,
        rent: anchor.web3.SYSVAR_RENT_PUBKEY,
      })
      .rpc({ skipPreflight: true });
    console.log("init_vault tx:", sig);
  } else {
    console.log("Devnet USDC vault already supported");
  }

  console.log("Program:", program.programId.toBase58());
  console.log("Config:", configPda.toBase58());
  console.log("Vault:", vaultPda.toBase58());
  console.log("Owner:", owner.publicKey.toBase58());
}

main().catch((err) => {
  console.error(err);
  process.exit(1);
});
