# Alpaca paper trading

Alpaca paper gives the desk real US equity data (the free IEX feed) and a paper venue that accepts
orders without real money.

## 1. Use a paper account nothing else trades on

Reconciliation compares the journal with what Alpaca reports. Positions or orders the desk did not
place make the account `divergent`, which holds new entries until you resolve them. Create a fresh
paper account in the Alpaca dashboard if another app already trades on yours.

## 2. Put the keys in `alpaca-keys.txt`

```sh
cp alpaca-keys.example.txt alpaca-keys.txt
chmod 600 alpaca-keys.txt
# then fill in APCA_API_KEY_ID= and APCA_API_SECRET_KEY= with an editor
```

The file is an env file for the services that talk to Alpaca: the order service, and the API,
research worker, exits and scheduler for quotes and bars. Alpaca issues one key pair for both
trading and market data, so those services all hold it. Git and the Docker build context ignore the
file. Never put live keys in it; the desk refuses live endpoints.

## 3. Switch the config

```sh
HARNESS_CONFIG=/app/config/harness.alpaca.yaml docker compose up -d
# or: ai-trader up --alpaca
```

The Alpaca config uses the `alpaca:iex` feed, the `U_ALPACA` universe and the account `ac_alpaca`.

## 4. Load instruments and daily bars

```sh
docker compose run --rm api ingest-alpaca \
  --symbols AAPL,MSFT,NVDA,AMZN,GOOGL,META,JPM,XOM,UNH,COST \
  --sectors AAPL=Technology,MSFT=Technology,NVDA=Technology,AMZN=Consumer,GOOGL=Communication,META=Communication,JPM=Financials,XOM=Energy,UNH=Health,COST=Staples
```

About 18 months of daily bars load by default (`--start` and `--end` change that). After the first
load the scheduler refreshes the last few sessions before each daily scan.

## 5. Arm the account

```sh
docker compose run --rm api arm ac_alpaca
```

Arming checks that the base URL is Alpaca's paper endpoint, that the keys work and that the account
is active. Until it passes, the account cannot send orders. The dashboard's **Arm account** button
does the same.

## 6. Run a cycle

Run a scan from the dashboard (or `docker compose run --rm api scan --account ac_alpaca --run-now`),
then approve a proposal during the entry window (09:35 to 10:30 New York time by default). The
order service sends it to Alpaca paper, and the **Book** tab shows the order, fill and position once
Alpaca confirms them.

## Troubleshooting

| Symptom | Likely cause |
|---|---|
| Arm fails with 401/403 | The keys are wrong, or they are live keys |
| Account shows *Divergent* | The paper account has positions or orders the desk did not place |
| Approval vetoed "outside entry window" | Approve between the configured `entry_window_et` times |
| Approval vetoed "stale quote" | The market is closed or the IEX quote is older than `max_quote_age_s` |
| No candidates | Too few bars loaded, or nothing passes the trend screen today |
