<?php

declare(strict_types=1);

namespace App;

final class Tally
{
    /** @var list<string> */
    public array $seen = [];

    /** @param list<mixed> $values */
    public static function words(array $values): int
    {
        $count = 0;
        foreach ($values as $value) {
            if (is_string($value)) {
                $count++;
            }
        }

        return $count;
    }

    public function note(string $name): string
    {
        return $this->add($name) ? 'new' : 'known';
    }

    public static function either(?string $own, ?string $other): ?string
    {
        return $own ?? $other;
    }

    private function add(string $name): bool
    {
        $isNew = !in_array($name, $this->seen, true);
        $this->seen[] = $name;

        return $isNew;
    }

    public function store(string $name): void
    {
        $this->add($name) || array_pop($this->seen);
    }
}
