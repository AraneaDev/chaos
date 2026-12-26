<?php

declare(strict_types=1);

/**
 * What the switches in an audited file ask. That file loads this one itself.
 */
final class ChaosRuntime
{
    /** The mutant that is switched on, 0 for none. */
    private static int $active = 0;

    /** @var array<int, true> */
    private static array $reached = [];

    /** @var array<string, true> */
    private static array $loaded = [];

    private static mixed $subject = null;

    private function __construct()
    {
    }

    /** Runs once, when this file is loaded: a test that changes the environment changes nothing. */
    public static function start(): void
    {
        self::$active = (int) getenv('CHAOS_MUTANT');
    }

    /** Writes down that the switch of this mutant was reached, and says if it is on. */
    public static function on(int $id): bool
    {
        self::$reached[$id] = true;

        return $id === self::$active;
    }

    /** The same without writing it down, for code that runs before the switch itself. */
    public static function is(int $id): bool
    {
        return $id === self::$active;
    }

    /** The audited file says that it runs. The token tells its copies apart. */
    public static function loaded(string $token): void
    {
        self::$loaded[$token] = true;
    }

    /** An object that is identical to nothing else, for an arm that is never chosen. */
    public static function nothing(): object
    {
        return new self();
    }

    /**
     * Gives back what it gets. PHP only lets a call stand where a parameter can be a reference,
     * so a switch around a call goes in here.
     */
    public static function value(mixed $value): mixed
    {
        return $value;
    }

    /** Keeps what a `match` is about, for an arm that throws what PHP throws without one. */
    public static function subject(mixed $value): mixed
    {
        return self::$subject = $value;
    }

    /** What `subject` got, which is not kept any longer. */
    public static function unmatched(): mixed
    {
        $value = self::$subject;
        self::$subject = null;

        return $value;
    }

    /** What to read a property from instead of from `null`, once that has given its warning. */
    public static function missing(mixed $value): object
    {
        return new self();
    }

    /** Only for `missing`. */
    public function __get(string $name): mixed
    {
        return null;
    }

    /**
     * What was reached since the last time this was asked.
     *
     * @return list<int>
     */
    public static function reached(): array
    {
        $reached = array_keys(self::$reached);
        self::$reached = [];

        return $reached;
    }

    /** @return list<string> */
    public static function tokens(): array
    {
        return array_map(strval(...), array_keys(self::$loaded));
    }
}

ChaosRuntime::start();
