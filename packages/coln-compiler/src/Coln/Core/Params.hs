-- SPDX-FileCopyrightText: 2026 Coln contributors
--
-- SPDX-License-Identifier: Apache-2.0 OR MIT
{-# LANGUAGE DeriveGeneric #-}

module Coln.Core.Params where

import Coln.Common
import GHC.Generics (Generic)
import Prettyprinter

-- Level stuff (levels, universes, function variants)
--------------------------------------------------------------------------------

data MLevel
  = Set
  | Theory
  | Top
  deriving (Eq, Show)

instance DPretty MLevel where
  dpretty = pretty . show

instance PartialOrd MLevel where
  leq l1 l2 = case (l1, l2) of
    (Set, _) -> True
    (Theory, Set) -> False
    (Theory, _) -> True
    (Top, Top) -> True
    (Top, _) -> False

maxMLevel :: MLevel -> MLevel -> MLevel
maxMLevel l1 l2
  | leq l1 l2 = l2
  | otherwise = l1

data HLevel
  = HUnit
  | HProp
  | HSet
  | HTop
  deriving (Eq, Show, Ord)

instance PartialOrd HLevel where
  leq l1 l2 = l1 <= l2

equalityHLevelOf :: HLevel -> HLevel
equalityHLevelOf = \case
  HUnit -> HUnit
  HProp -> HUnit
  HSet -> HProp
  HTop -> HTop

class HLevelOf a where
  hlevelOf :: a -> HLevel

data Level = Level
  { mlevel :: MLevel
  , hlevel :: HLevel
  }
  deriving (Eq, Show)

instance PartialOrd Level where
  leq (Level s1 h1) (Level s2 h2) = s1 `leq` s2 && h1 `leq` h2

maxLevel :: Level -> Level -> Level
maxLevel l1 l2 = Level (maxMLevel l1.mlevel l2.mlevel) (max l1.hlevel l2.hlevel)

class LevelOf a where
  levelOf :: a -> Level

data Universe
  = PropU
  | SetU
  | TheoryU
  deriving (Eq, Show)

decodesInto :: Universe -> Level
decodesInto = \case
  PropU -> Level Set HProp
  SetU -> Level Set HSet
  TheoryU -> Level Theory HSet

codesInto :: Universe -> Level
codesInto = \case
  PropU -> Level Theory HSet
  SetU -> Level Theory HSet
  TheoryU -> Level Top HSet

instance Pretty Universe where
  pretty = \case
    PropU -> "Prop"
    SetU -> "Set"
    TheoryU -> "Theory"

universeFor :: Level -> Maybe Universe
universeFor = \case
  Level Set (HUnit; HProp) -> Just PropU
  Level Set HSet -> Just SetU
  Level Theory (HSet; HProp) -> Just TheoryU
  Level _ _ -> Nothing

data FunctionVariantMLevel
  = SetTheory
  | TheoryTop
  deriving (Eq, Show)

functionMLevelFor :: MLevel -> MLevel -> Maybe FunctionVariantMLevel
functionMLevelFor v1 v2 = case (v1, v2) of
  (Set, (Set; Theory)) -> pure SetTheory
  (Set, Top) -> pure TheoryTop
  (Theory, _) -> pure TheoryTop
  (Top, _) -> Nothing

functionVariantFor :: Mode -> Level -> Level -> Maybe FunctionVariant
functionVariantFor m dom cod = do
  l <- functionMLevelFor dom.mlevel cod.mlevel
  pure (FunctionVariant l cod.hlevel m)

data FunctionVariant = FunctionVariant
  { mlevel :: FunctionVariantMLevel
  , hlevel :: HLevel
  , domainMode :: Mode
  }
  deriving (Eq, Show)

instance Pretty FunctionVariant where
  pretty = pretty . show

instance LevelOf FunctionVariant where
  levelOf v = Level (codOf v) v.hlevel

class HasCodomain a b | a -> b where
  codOf :: a -> b

instance HasCodomain FunctionVariant MLevel where
  codOf v = case v.mlevel of
    SetTheory -> Theory
    TheoryTop -> Top

-- Case
--------------------------------------------------------------------------------

type data Case = Nominative | Descriptive

type N = Nominative

type D = Descriptive

data SCase :: Case -> Type where
  SNominative :: SCase Nominative
  SDescriptive :: SCase Descriptive

-- Literals
--------------------------------------------------------------------------------

data Literal
  = LitInt Int
  | LitString Text
  deriving (Show, Eq)

instance Pretty Literal where
  pretty = \case
    LitInt i -> pretty i
    LitString t -> "\"" <> pretty t <> "\""

data BuiltinTy
  = BuiltinInt
  | BuiltinString
  deriving (Eq, Generic)

instance Show BuiltinTy where
  show = \case
    BuiltinInt -> "Int"
    BuiltinString -> "String"

-- Context shape
--------------------------------------------------------------------------------

data CtxShape = CtxShape {len :: Int, names :: Bwd Name}

-- Binder entries
--------------------------------------------------------------------------------

data AbsEntry = Named Name | Anonymous
  deriving (Show)

isNamedEntry :: AbsEntry -> Bool
isNamedEntry (Named _) = True
isNamedEntry Anonymous = False

entryName :: AbsEntry -> Maybe Name
entryName (Named n) = Just n
entryName Anonymous = Nothing

-- Realms
--------------------------------------------------------------------------------

type RealmId = Name

type Path = Bwd Name

newtype TableName = TableName {name :: Text}
  deriving (Eq, Ord, Show)

instance DPretty TableName where
  dpretty tn = pretty tn.name

tableName :: Path -> TableName
tableName = TableName . renderText . concatWith (surround dot) . fmap dpretty . toList

-- Mode
--------------------------------------------------------------------------------

data Mode = Inductive | Conjunctive
  deriving (Show, Eq, Ord)

instance DPretty Mode where
  dpretty = pretty . show

-- Attrs for Decls
--------------------------------------------------------------------------------

data Attr = AttrExpectedError Text
  deriving (Show, Eq, Ord)

instance DPretty Attr where
  dpretty (AttrExpectedError e) = "expected-error" <+> pretty e

-- Definition scope
--------------------------------------------------------------------------------

type data DefinitionScope = Local | Global

newtype DeclarationId = DeclarationId Path
  deriving (Eq, Ord, Show)
