<?php

declare(strict_types=1);

namespace App;

final class Register
{
    /**
     * @param list<string> $names
     * @return list<string>
     */
    public static function tidy(array $names): array
    {
        $kept = [];
        foreach ($names as $name) {
            if ($name === '') {
                continue;
            }
            $kept[] = trim($name);
        }

        return array_reverse($kept);
    }

    public static function best(int $first, int $second): int
    {
        return max($first, $second);
    }

    public static function shout(string $name): string
    {
        return strtoupper($name);
    }
}
