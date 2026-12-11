// VWAP reversion
// Intraday: buys a stretch below the session's VWAP and aims back at it. Stays out near the close.
let stretch = param("stretch", 1.5, 0.5, 5.0);

fn signal() {
    let gap = (vwap() - close()) / atr(14);
    if in_position() && close() >= vwap() { return sell(0.7, "back at VWAP"); }
    if minutes_since_open() < 30 || minutes_to_close() < 45 { return hold("outside the trading window"); }
    if gap > stretch && rsi(14) < 40.0 {
        return buy(0.6, `${gap.round()} ATR under VWAP`, #{ stop: close() - 1.0 * atr(14), target: vwap() });
    }
    hold()
}
