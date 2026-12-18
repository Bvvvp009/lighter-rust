// hash-verification prints the signed message hash (`txInfo.Hash(chainId)`) for
// a set of Lighter transactions at fixed inputs. The Rust SDK's
// `api_client::tx::tests` (and the parity test) consume these hex vectors to
// prove the Rust signer matches `lighter-go` byte-for-byte.
package main

import (
	"encoding/hex"
	"fmt"

	gFp5 "github.com/elliottech/poseidon_crypto/field/goldilocks_quintic_extension"

	"github.com/elliottech/lighter-go/types/txtypes"
)

const chainID = uint32(304)

func mustHash(t txtypes.TxInfo) string {
	h, err := t.Hash(chainID)
	if err != nil {
		panic(err)
	}
	return hex.EncodeToString(h)
}

func main() {
	// Shared fixed inputs (must match the Rust parity test).
	const (
		account   = int64(1)
		apiKey    = uint8(0)
		nonce     = int64(7)
		expiredAt = int64(1700000000000)
	)

	vectors := map[string]string{}

	// CreateOrder (no attributes)
	vectors["create_order"] = mustHash(&txtypes.L2CreateOrderTxInfo{
		AccountIndex: account,
		ApiKeyIndex:  apiKey,
		OrderInfo: &txtypes.OrderInfo{
			MarketIndex:      0,
			ClientOrderIndex: 1,
			BaseAmount:       10,
			Price:            100,
			IsAsk:            0,
			Type:             0,
			TimeInForce:      0,
			ReduceOnly:       0,
			TriggerPrice:     0,
			OrderExpiry:      0,
		},
		ExpiredAt:      expiredAt,
		Nonce:          nonce,
		L2TxAttributes: txtypes.L2TxAttributes{},
	})

	// CreateOrder WITH integrator attributes (non-empty attributes path)
	vectors["create_order_with_attrs"] = mustHash(&txtypes.L2CreateOrderTxInfo{
		AccountIndex: account,
		ApiKeyIndex:  apiKey,
		OrderInfo: &txtypes.OrderInfo{
			MarketIndex:      0,
			ClientOrderIndex: 1,
			BaseAmount:       10,
			Price:            100,
			IsAsk:            0,
			Type:             0,
			TimeInForce:      0,
			ReduceOnly:       0,
			TriggerPrice:     0,
			OrderExpiry:      0,
		},
		ExpiredAt: expiredAt,
		Nonce:     nonce,
		L2TxAttributes: txtypes.L2TxAttributes{
			txtypes.AttributeTypeIntegratorAccountIndex: 42,
			txtypes.AttributeTypeIntegratorTakerFee:     1000,
			txtypes.AttributeTypeIntegratorMakerFee:     2000,
		},
	})

	// CancelOrder
	vectors["cancel_order"] = mustHash(&txtypes.L2CancelOrderTxInfo{
		AccountIndex:   account,
		ApiKeyIndex:    apiKey,
		MarketIndex:    0,
		Index:          5,
		ExpiredAt:      expiredAt,
		Nonce:          nonce,
		L2TxAttributes: txtypes.L2TxAttributes{},
	})

	// Withdraw (USDC, perps route) — confirms AssetIndex+RouteType are hashed.
	vectors["withdraw_usdc"] = mustHash(&txtypes.L2WithdrawTxInfo{
		FromAccountIndex: account,
		ApiKeyIndex:      apiKey,
		AssetIndex:       3,
		RouteType:        0,
		Amount:           1_000_000,
		ExpiredAt:        expiredAt,
		Nonce:            nonce,
		L2TxAttributes:   txtypes.L2TxAttributes{},
	})

	// Transfer
	vectors["transfer"] = mustHash(&txtypes.L2TransferTxInfo{
		FromAccountIndex: account,
		ApiKeyIndex:      apiKey,
		ToAccountIndex:   2,
		AssetIndex:       3,
		FromRouteType:    0,
		ToRouteType:      0,
		Amount:           1_000_000,
		USDCFee:          0,
		Memo:             [32]byte{},
		ExpiredAt:        expiredAt,
		Nonce:            nonce,
		L2TxAttributes:   txtypes.L2TxAttributes{},
	})

	// UpdateLeverage
	vectors["update_leverage"] = mustHash(&txtypes.L2UpdateLeverageTxInfo{
		AccountIndex:          account,
		ApiKeyIndex:           apiKey,
		MarketIndex:           0,
		InitialMarginFraction: 3333,
		MarginMode:            0,
		ExpiredAt:             expiredAt,
		Nonce:                 nonce,
		L2TxAttributes:        txtypes.L2TxAttributes{},
	})

	// UpdateMargin
	vectors["update_margin"] = mustHash(&txtypes.L2UpdateMarginTxInfo{
		AccountIndex:   account,
		ApiKeyIndex:    apiKey,
		MarketIndex:    0,
		USDCAmount:     500_000,
		Direction:      1,
		ExpiredAt:      expiredAt,
		Nonce:          nonce,
		L2TxAttributes: txtypes.L2TxAttributes{},
	})

	// UpdateAccountAssetConfig (tx type 42)
	vectors["update_account_asset_config"] = mustHash(&txtypes.L2UpdateAccountAssetConfigTxInfo{
		AccountIndex:    account,
		ApiKeyIndex:     apiKey,
		AssetIndex:      3,
		AssetMarginMode: 1,
		ExpiredAt:       expiredAt,
		Nonce:           nonce,
		L2TxAttributes:  txtypes.L2TxAttributes{},
	})

	// ChangePubKey — use the zero Fp5 element as a canonical 40-byte pubkey.
	pk := gFp5.Element{}.ToLittleEndianBytes()
	vectors["change_pub_key"] = mustHash(&txtypes.L2ChangePubKeyTxInfo{
		AccountIndex:   account,
		ApiKeyIndex:    apiKey,
		PubKey:         pk[:],
		ExpiredAt:      expiredAt,
		Nonce:          nonce,
		L2TxAttributes: txtypes.L2TxAttributes{},
	})

	// ApproveIntegrator
	vectors["approve_integrator"] = mustHash(&txtypes.L2ApproveIntegratorTxInfo{
		AccountIndex:           account,
		ApiKeyIndex:            apiKey,
		IntegratorAccountIndex: 42,
		MaxPerpsTakerFee:       10,
		MaxPerpsMakerFee:       20,
		MaxSpotTakerFee:        30,
		MaxSpotMakerFee:        40,
		ApprovalExpiry:         1_900_000_000_000,
		ExpiredAt:              expiredAt,
		Nonce:                  nonce,
		L2TxAttributes:         txtypes.L2TxAttributes{},
	})

	// Remaining request types: keep the Rust parity suite pinned to this Go
	// implementation, not just to the Rust field ordering it mirrors.
	vectors["cancel_all_orders"] = mustHash(&txtypes.L2CancelAllOrdersTxInfo{
		AccountIndex: account, ApiKeyIndex: apiKey, TimeInForce: 0, Time: 0,
		ExpiredAt: expiredAt, Nonce: nonce, L2TxAttributes: txtypes.L2TxAttributes{},
	})
	vectors["modify_order"] = mustHash(&txtypes.L2ModifyOrderTxInfo{
		AccountIndex: account, ApiKeyIndex: apiKey, MarketIndex: 1, Index: 5,
		BaseAmount: 100, Price: 110, TriggerPrice: 10,
		ExpiredAt: expiredAt, Nonce: nonce, L2TxAttributes: txtypes.L2TxAttributes{},
	})
	vectors["create_sub_account"] = mustHash(&txtypes.L2CreateSubAccountTxInfo{
		AccountIndex: account, ApiKeyIndex: apiKey, ExpiredAt: expiredAt, Nonce: nonce,
		L2TxAttributes: txtypes.L2TxAttributes{},
	})
	vectors["create_public_pool"] = mustHash(&txtypes.L2CreatePublicPoolTxInfo{
		AccountIndex: account, ApiKeyIndex: apiKey, OperatorFee: 1000,
		InitialTotalShares: 1_000_000, MinOperatorShareRate: 500,
		ExpiredAt: expiredAt, Nonce: nonce, L2TxAttributes: txtypes.L2TxAttributes{},
	})
	vectors["update_public_pool"] = mustHash(&txtypes.L2UpdatePublicPoolTxInfo{
		AccountIndex: account, ApiKeyIndex: apiKey, PublicPoolIndex: 2, Status: 1,
		OperatorFee: 1000, MinOperatorShareRate: 500,
		ExpiredAt: expiredAt, Nonce: nonce, L2TxAttributes: txtypes.L2TxAttributes{},
	})
	vectors["mint_shares"] = mustHash(&txtypes.L2MintSharesTxInfo{
		AccountIndex: account, ApiKeyIndex: apiKey, PublicPoolIndex: 2, ShareAmount: 1000,
		ExpiredAt: expiredAt, Nonce: nonce, L2TxAttributes: txtypes.L2TxAttributes{},
	})
	vectors["burn_shares"] = mustHash(&txtypes.L2BurnSharesTxInfo{
		AccountIndex: account, ApiKeyIndex: apiKey, PublicPoolIndex: 2, ShareAmount: 1000,
		ExpiredAt: expiredAt, Nonce: nonce, L2TxAttributes: txtypes.L2TxAttributes{},
	})
	vectors["update_account_config"] = mustHash(&txtypes.L2UpdateAccountConfigTxInfo{
		AccountIndex: account, ApiKeyIndex: apiKey, AccountTradingMode: 1,
		ExpiredAt: expiredAt, Nonce: nonce, L2TxAttributes: txtypes.L2TxAttributes{},
	})
	vectors["stake_assets"] = mustHash(&txtypes.L2StakeAssetsTxInfo{
		AccountIndex: account, ApiKeyIndex: apiKey, StakingPoolIndex: 2, ShareAmount: 1000,
		ExpiredAt: expiredAt, Nonce: nonce, L2TxAttributes: txtypes.L2TxAttributes{},
	})
	vectors["unstake_assets"] = mustHash(&txtypes.L2UnstakeAssetsTxInfo{
		AccountIndex: account, ApiKeyIndex: apiKey, StakingPoolIndex: 2, ShareAmount: 1000,
		ExpiredAt: expiredAt, Nonce: nonce, L2TxAttributes: txtypes.L2TxAttributes{},
	})
	vectors["grouped_orders"] = mustHash(&txtypes.L2CreateGroupedOrdersTxInfo{
		AccountIndex: account, ApiKeyIndex: apiKey, GroupingType: 2,
		Orders: []*txtypes.OrderInfo{
			{MarketIndex: 1, ClientOrderIndex: 101, BaseAmount: 200, Price: 300, IsAsk: 0, Type: 0, TimeInForce: 1, ReduceOnly: 0, TriggerPrice: 0, OrderExpiry: 1_700_003_600_000},
			{MarketIndex: 1, ClientOrderIndex: 102, BaseAmount: 200, Price: 250, IsAsk: 1, Type: 0, TimeInForce: 1, ReduceOnly: 0, TriggerPrice: 0, OrderExpiry: 1_700_003_600_000},
		},
		ExpiredAt: expiredAt, Nonce: nonce, L2TxAttributes: txtypes.L2TxAttributes{},
	})
	// BO markets use the ordinary CreateOrder transaction (tx 14). API key 5
	// is used here to model the identity field of a maker-only key; maker-only
	// permission itself is enforced by the server and is not part of the hash.
	vectors["create_binary_options_order"] = mustHash(&txtypes.L2CreateOrderTxInfo{
		AccountIndex: account, ApiKeyIndex: 5,
		OrderInfo: &txtypes.OrderInfo{
			MarketIndex: 1001, ClientOrderIndex: 123, BaseAmount: 100, Price: 250,
			IsAsk: 0, Type: 0, TimeInForce: 2, ReduceOnly: 0, TriggerPrice: 0,
			OrderExpiry: 1_900_000_000_000,
		},
		ExpiredAt: expiredAt, Nonce: nonce, L2TxAttributes: txtypes.L2TxAttributes{},
	})

	// Print as a parseable map the Rust test can ingest.
	fmt.Println("=== BEGIN VECTORS ===")
	for k, v := range vectors {
		fmt.Printf("%s=%s\n", k, v)
	}
	fmt.Println("=== END VECTORS ===")
}
