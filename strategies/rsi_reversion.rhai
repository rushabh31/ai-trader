// RSI mean reversion
// Buys a deep dip in a stock that is still above its long average, and sells the bounce.
let length = param("length", 14, 2, 50);
let low = param("oversold", 30, 5, 45);
let high = param("overbought", 65, 55, 95);

fn signal() {
    let r = rsi(length);
    if in_position() && r > high { return sell(0.7, `RSI ${r.round()} is back above ${high}`); }
    if r < low && close() > sma(100) {
        // The further under the line, the stronger the vote.
        let strength = 0.5 + (low - r) / 40.0;
        return buy(strength, `RSI ${r.round()} under ${low}, above the 100 average`,
                   #{ stop: close() - 1.5 * atr(14), target: sma(20) });
    }
    hold()
}
