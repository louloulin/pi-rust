(function (clock, startedAt, seed) {
	"use strict";
	// Deterministic mode (`CodemodeSandbox::start`). Evaluated before the prelude, so the prelude's
	// lockdown freezes what is installed here.
	//
	// The wasm port of this package controls the engine's WASI clock and random source. A native
	// QuickJS has no such hook, so the same observable behavior is installed from JavaScript:
	// a virtual clock behind Date and performance, a seeded Math.random, and UTC local time.
	// `clock()` is the host's virtual time in ms since the epoch.
	const NativeDate = Date;
	const proto = NativeDate.prototype;

	function VirtualDate(...args) {
		if (!new.target) return proto.toString.call(new NativeDate(Math.round(clock())));
		let value;
		if (args.length === 0) value = Math.round(clock());
		else if (args.length === 1) value = args[0];
		else value = NativeDate.UTC(...args);
		return Reflect.construct(NativeDate, [value], new.target);
	}
	VirtualDate.prototype = proto;
	Object.defineProperty(proto, "constructor", { value: VirtualDate, writable: true, configurable: true });
	VirtualDate.now = function now() {
		return Math.round(clock());
	};
	VirtualDate.parse = NativeDate.parse;
	VirtualDate.UTC = NativeDate.UTC;
	globalThis.Date = VirtualDate;

	// Local time is UTC whatever the host's timezone.
	for (const part of ["FullYear", "Month", "Date", "Day", "Hours", "Minutes", "Seconds", "Milliseconds"]) {
		proto["get" + part] = proto["getUTC" + part];
	}
	for (const part of ["FullYear", "Month", "Date", "Hours", "Minutes", "Seconds", "Milliseconds"]) {
		proto["set" + part] = proto["setUTC" + part];
	}
	proto.getTimezoneOffset = function getTimezoneOffset() {
		return Number.isNaN(this.getTime()) ? NaN : 0;
	};
	const DAYS = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
	const MONTHS = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];
	const pad = (value, width) => String(value).padStart(width, "0");
	function dateText(date) {
		const year = date.getUTCFullYear();
		return (
			DAYS[date.getUTCDay()] + " " + MONTHS[date.getUTCMonth()] + " " + pad(date.getUTCDate(), 2) + " " +
			(year < 0 ? "-" : "") + pad(Math.abs(year), 4)
		);
	}
	function timeText(date) {
		return (
			pad(date.getUTCHours(), 2) + ":" + pad(date.getUTCMinutes(), 2) + ":" + pad(date.getUTCSeconds(), 2) +
			" GMT+0000 (Coordinated Universal Time)"
		);
	}
	proto.toDateString = function toDateString() {
		return Number.isNaN(this.getTime()) ? "Invalid Date" : dateText(this);
	};
	proto.toTimeString = function toTimeString() {
		return Number.isNaN(this.getTime()) ? "Invalid Date" : timeText(this);
	};
	proto.toString = function toString() {
		return Number.isNaN(this.getTime()) ? "Invalid Date" : dateText(this) + " " + timeText(this);
	};

	Object.defineProperty(globalThis, "performance", {
		value: Object.freeze({
			now: () => Math.round(clock() - startedAt),
			timeOrigin: startedAt,
		}),
		writable: true,
		configurable: true,
		enumerable: false,
	});

	// mulberry32, two draws per double.
	let state = (seed ^ 0x9e3779b9) >>> 0;
	const next32 = () => {
		state = (state + 0x6d2b79f5) >>> 0;
		let value = Math.imul(state ^ (state >>> 15), 1 | state);
		value = (value + Math.imul(value ^ (value >>> 7), 61 | value)) ^ value;
		return (value ^ (value >>> 14)) >>> 0;
	};
	Math.random = function random() {
		const high = next32() >>> 5;
		const low = next32() >>> 6;
		return (high * 67108864 + low) / 9007199254740992;
	};

	delete globalThis.WeakRef;
	delete globalThis.FinalizationRegistry;
})
