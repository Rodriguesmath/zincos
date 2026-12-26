from typing import Mapping


class RangeService:
    @property
    def synonyms(self) -> dict[str, set[str]]:
        return self._synonyms

    @synonyms.setter
    def synonyms(self, value: Mapping[str, set[str]]) -> None:
        self._synonyms = dict(value)

    def set_db_allergen_synonyms(
        self,
        synonyms: Mapping[str, set[str]],
        *,
        strict: bool = False,
    ) -> None:
        normalized = {k.lower(): set(v) for k, v in synonyms.items()}
        if strict:
            self._synonyms = normalized
        else:
            self._synonyms.update(normalized)

    # Neighbor comment that must NOT belong to set_db_allergen_synonyms
    @decorator_with_args(
        name="remote",
        retries=3,
    )
    async def fetch_remote(
        self,
        url: str,
    ) -> str:
        """Docstring with column-0 line:
raw_col0_line
        """
        data = await self._get(url)
        return data

    def outer_fn(self, x: int) -> int:
        def inner_fn(y: int) -> int:
            return y + 1

        return inner_fn(x)


def one_liner(x: int) -> int: return x * 2
# Neighbor comment after one_liner
def after_one_liner() -> int:
    return 99
