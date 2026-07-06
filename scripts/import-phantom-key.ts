/**
 * Convert a Phantom-exported base58 private key into a Solana CLI keypair JSON file.
 *
 * Usage:
 *   PHANTOM_KEY="<base58-secret>" yarn import-keypair
 *   PHANTOM_KEY="<base58-secret>" KEYPAIR_OUT=./deploy-keypair.json yarn import-keypair
 */
import { Keypair } from "@solana/web3.js";
import bs58 from "bs58";
import * as fs from "fs";
import * as path from "path";

const secret = process.env.PHANTOM_KEY?.trim();
if (!secret) {
  console.error("Set PHANTOM_KEY to your Phantom-exported base58 private key.");
  process.exit(1);
}

const outPath = path.resolve(
  process.env.KEYPAIR_OUT || "deploy-keypair.json"
);

const keypair = Keypair.fromSecretKey(bs58.decode(secret));
fs.writeFileSync(outPath, JSON.stringify(Array.from(keypair.secretKey)));

console.log("Wrote:", outPath);
console.log("Pubkey:", keypair.publicKey.toBase58());
