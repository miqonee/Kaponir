"use strict";
// This realm runs only the bundled analyzer. For matchAll, QuickJS constructs
// a matcher with (original, original.flags), recompiling the Unicode pattern
// for every line. The one-argument constructor shares its immutable bytecode
// and still creates a fresh matcher with independent lastIndex. Let the built-in
// handle changes of flags (for example the sticky matcher used by split).
Object.defineProperty(RegExp, Symbol.species, {
    value: function SessionMatcher(pattern, flags) {
        return pattern instanceof RegExp && flags === pattern.flags
            ? new RegExp(pattern)
            : new RegExp(pattern, flags);
    }
});
