<?php

declare(strict_types=1);

namespace App;

enum Signal: string
{
    case Stop = 'stop';
    case Slow = 'slow';
    case Go = 'go';

    public const self START = self::Stop;

    public function speed(): int
    {
        return match ($this) {
            self::Stop => 0,
            self::Slow => 30,
            self::Go => 80,
        };
    }

    public static function read(string $text): self
    {
        return self::tryFrom($text) ?? self::START;
    }
}
