// Donchian breakout
// Buys a close above the highest high of the last N bars. The stop trails the channel's low.
let entry = param("entry", 20, 5, 200);
let exit = param("exit", 10, 3, 100);

fn signal() {
    if in_position() {
        if close() < lowest(exit, 1) { return sell(0.7, `close under the ${exit}-bar low`); }
        return hold(#{ stop: lowest(exit) });
    }
    if close() > highest(entry, 1) && adx(14) > 20.0 {
        return buy(0.7, `close above the ${entry}-bar high with a trend (ADX ${adx(14).round()})`,
                   #{ stop: lowest(exit), target: close() + 4.0 * atr(14) });
    }
    hold()
}
