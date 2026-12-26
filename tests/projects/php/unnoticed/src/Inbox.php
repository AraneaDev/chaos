<?php

declare(strict_types=1);

namespace App;

final class Inbox
{
    /** @param array<string, mixed> $letter */
    public static function sender(array $letter): string
    {
        try {
            return self::clean($letter['from']);
        } catch (\Throwable) {
            return 'unknown';
        }
    }

    public static function sheets(int $pages): int
    {
        try {
            return self::half($pages) + 1;
        } catch (\TypeError) {
            return 1;
        }
    }

    private static function clean(string $name): string
    {
        return ucfirst($name);
    }

    private static function half(int $pages): int
    {
        return $pages / 2;
    }
}
